use super::invoicing::{client_from_keychain, person_name, sv};
use super::now_utc;
use crate::commands::settings::{get_raw, put_raw};
use crate::error::{AppError, AppResult};
use crate::models::{Payment, SyncResult};
use crate::state::AppState;
use chrono::NaiveDate;
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::HashSet;
use tauri::State;

const LAST_SYNC_KEY: &str = "sevdesk.last_history_sync";

/// Alle bisherigen Einnahmen enthalten 19 % Umsatzsteuer. Bewusst nicht der
/// Satz aus den Einstellungen: der gilt für neue Rechnungen und dürfte
/// vergangene Eingänge nicht rückwirkend verändern.
const RECEIPT_TAX_RATE: f64 = 0.19;

struct InvoiceRow {
    id: String,
    contact_id: Option<String>,
    contact_name: Option<String>,
    number: Option<String>,
    status: String,
    date: String,
    net_cents: i64,
}

struct PaymentRow {
    id: String,
    date: String,
    cents: i64,
    /// Nettobetrag aus dem zugehörigen Beleg, nur bei Ausgängen.
    net_cents: Option<i64>,
    party: Option<String>,
    purpose: Option<String>,
    counted: bool,
}

struct Voucher {
    date: NaiveDate,
    net_cents: i64,
    gross_cents: i64,
}

/// SevDesk liefert Beträge je nach Feld als Zahl oder als String.
fn cents(value: &Value, key: &str) -> Option<i64> {
    let amount: f64 = sv(value, key)?.parse().ok()?;
    Some((amount * 100.0).round() as i64)
}

/// Kalendertag eines Zeitstempels. SevDesk schickt ihn mit deutschem Offset,
/// der Datumsteil ist also bereits der richtige Tag.
fn day(value: &Value, key: &str) -> Option<String> {
    sv(value, key)?.get(..10).map(str::to_string)
}

fn net_of(gross_cents: i64) -> i64 {
    (gross_cents as f64 / (1.0 + RECEIPT_TAX_RATE)).round() as i64
}

fn max_digit_run(text: &str) -> usize {
    text.split(|c: char| !c.is_ascii_digit()).map(str::len).max().unwrap_or(0)
}

/// Nennt der Verwendungszweck eine Rechnungsnummer? Erkannt werden „RE-26121“,
/// „RE 26121“, „RE2508001“, „Rechnung 1234“ und eine reine Nummer wie „2507001“.
fn mentions_invoice(purpose: &str) -> bool {
    let text = purpose.trim().to_uppercase();
    if (6..=8).contains(&text.len()) && text.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    if (text.contains("RECHNUNG") || text.contains("INVOICE")) && max_digit_run(&text) >= 4 {
        return true;
    }
    text.match_indices("RE").any(|(at, _)| {
        let starts_word = !text[..at].chars().next_back().is_some_and(char::is_alphanumeric);
        let rest = text[at + 2..].trim_start_matches([' ', '-', '.', ':', '#']);
        starts_word && rest.chars().take_while(char::is_ascii_digit).count() >= 4
    })
}

/// Status 300 ist in SevDesk „privat“, ab 200 ist die Buchung einer Rechnung
/// oder einem Beleg zugeordnet.
fn counts_as_income(status: i64, purpose: &str) -> bool {
    match status {
        300 => false,
        s if s >= 200 => true,
        _ => mentions_invoice(purpose),
    }
}

fn parse_invoice(value: &Value) -> Option<InvoiceRow> {
    let kind = sv(value, "invoiceType").unwrap_or_default();
    let status = sv(value, "status")?;
    // Mahnungen und Vorlagen für wiederkehrende Rechnungen sind kein Umsatz.
    if matches!(kind.as_str(), "MA" | "WKR") || status == "50" {
        return None;
    }
    let net = cents(value, "sumNet")?;
    let contact = value.get("contact");
    Some(InvoiceRow {
        id: sv(value, "id")?,
        contact_id: contact.and_then(|c| sv(c, "id")),
        contact_name: contact
            .and_then(|c| sv(c, "name").or_else(|| person_name(c)))
            .or_else(|| sv(value, "addressName")),
        number: sv(value, "invoiceNumber"),
        status,
        date: day(value, "invoiceDate")?,
        // Eine Stornorechnung hebt ihr Original auf.
        net_cents: if kind == "SR" { -net.abs() } else { net },
    })
}

/// Zahlungen ans Finanzamt sind Steuern und keine Betriebsausgabe: Die
/// Umsatzsteuer steckt in den Nettosummen ohnehin nicht drin.
fn is_tax_payment(party: &str, purpose: &str) -> bool {
    let text = format!("{party} {purpose}").to_uppercase();
    ["FINANZAMT", "FINANZKASSE", "STEUERKASSE"].iter().any(|word| text.contains(word))
}

fn parse_expense_voucher(value: &Value) -> Option<Voucher> {
    // „C“ sind Ausgabenbelege, „D“ Einnahmen; Status 50 ist ein Entwurf.
    if sv(value, "creditDebit").as_deref() != Some("C") || sv(value, "status").as_deref() == Some("50") {
        return None;
    }
    Some(Voucher {
        date: NaiveDate::parse_from_str(&day(value, "voucherDate")?, "%Y-%m-%d").ok()?,
        net_cents: cents(value, "sumNet")?,
        gross_cents: cents(value, "sumGross")?,
    })
}

/// Nimmt den zeitlich nächsten Beleg mit genau diesem Bruttobetrag heraus.
/// Jeder Beleg passt so nur zu einer Abbuchung.
fn take_voucher(vouchers: &mut Vec<Voucher>, paid_on: &str, gross_cents: i64) -> Option<Voucher> {
    let paid_on = NaiveDate::parse_from_str(paid_on, "%Y-%m-%d").ok()?;
    let (index, _) = vouchers
        .iter()
        .enumerate()
        .filter(|(_, v)| v.gross_cents == gross_cents)
        .map(|(index, v)| (index, (paid_on - v.date).num_days()))
        .filter(|(_, days)| (-14..=60).contains(days))
        .min_by_key(|(_, days)| days.abs())?;
    Some(vouchers.swap_remove(index))
}

/// Ein- und Ausgänge aller Konten; Ausgänge haben negative Beträge.
fn parse_payments(accounts: &[Value], transactions: &[Value], vouchers: &[Value]) -> Vec<PaymentRow> {
    let online: HashSet<String> = accounts
        .iter()
        .filter(|a| sv(a, "type").as_deref() == Some("online"))
        .filter_map(|a| sv(a, "id"))
        .collect();
    let is_online = |t: &Value| {
        t.get("checkAccount")
            .and_then(|a| sv(a, "id"))
            .is_some_and(|id| online.contains(&id))
    };
    // Manuell geführte Konten enthalten teils dieselbe Zahlung wie das
    // Bankkonto — die darf nicht doppelt zählen.
    let on_bank: HashSet<(String, i64)> = transactions
        .iter()
        .filter(|t| is_online(t))
        .filter_map(|t| Some((day(t, "valueDate")?, cents(t, "amount")?)))
        .collect();

    let mut rows: Vec<(i64, PaymentRow)> = transactions
        .iter()
        .filter_map(|t| {
            let amount = cents(t, "amount")?;
            let date = day(t, "valueDate")?;
            if amount == 0 || (!is_online(t) && on_bank.contains(&(date.clone(), amount))) {
                return None;
            }
            let purpose = sv(t, "paymtPurpose");
            let status = sv(t, "status").and_then(|s| s.parse().ok()).unwrap_or(100);
            let row = PaymentRow {
                id: sv(t, "id")?,
                date,
                cents: amount,
                net_cents: None,
                party: sv(t, "payeePayerName"),
                counted: amount > 0 && counts_as_income(status, purpose.as_deref().unwrap_or("")),
                purpose,
            };
            Some((status, row))
        })
        .collect();

    // Zugeordnete Abbuchungen suchen ihren Beleg zuerst, damit ihn keine
    // zufällig gleich hohe, nicht zugeordnete Abbuchung wegnimmt.
    let mut vouchers: Vec<Voucher> = vouchers.iter().filter_map(parse_expense_voucher).collect();
    for assigned in [true, false] {
        for (status, row) in rows.iter_mut() {
            let text = |value: &Option<String>| value.clone().unwrap_or_default();
            if row.cents > 0
                || (*status >= 200) != assigned
                || *status == 300
                || is_tax_payment(&text(&row.party), &text(&row.purpose))
            {
                continue;
            }
            let voucher = take_voucher(&mut vouchers, &row.date, -row.cents);
            row.counted = assigned || voucher.is_some();
            row.net_cents = voucher.map(|v| -v.net_cents);
        }
    }
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Ersetzt den lokalen Spiegel in einer Transaktion. Von Hand gesetzte
/// Einordnungen der Zahlungen bleiben erhalten.
fn store(conn: &mut Connection, invoices: &[InvoiceRow], payments: &[PaymentRow]) -> AppResult<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM sevdesk_invoices", [])?;
    for i in invoices {
        tx.execute(
            "INSERT INTO sevdesk_invoices
                (sevdesk_id, contact_id, contact_name, invoice_number, status, invoice_date, net_cents)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![i.id, i.contact_id, i.contact_name, i.number, i.status, i.date, i.net_cents],
        )?;
    }

    let mut manual: Vec<(String, bool)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT sevdesk_id, user_counted FROM sevdesk_transactions WHERE user_counted IS NOT NULL",
        )?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            manual.push(row?);
        }
    }
    tx.execute("DELETE FROM sevdesk_transactions", [])?;
    for p in payments {
        tx.execute(
            "INSERT INTO sevdesk_transactions
                (sevdesk_id, value_date, amount_cents, net_cents, party, purpose, auto_counted)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![p.id, p.date, p.cents, p.net_cents, p.party, p.purpose, p.counted],
        )?;
    }
    for (id, counted) in manual {
        tx.execute(
            "UPDATE sevdesk_transactions SET user_counted = ?2 WHERE sevdesk_id = ?1",
            params![id, counted],
        )?;
    }
    put_raw(&tx, LAST_SYNC_KEY, &now_utc())?;
    tx.commit()?;
    Ok(())
}

pub fn last_sync(conn: &Connection) -> AppResult<Option<String>> {
    get_raw(conn, LAST_SYNC_KEY)
}

pub fn list_receipts(conn: &Connection) -> AppResult<Vec<Payment>> {
    list_payments(conn, 1)
}

/// Ausgänge mit positiven Beträgen.
pub fn list_expenses(conn: &Connection) -> AppResult<Vec<Payment>> {
    list_payments(conn, -1)
}

fn list_payments(conn: &Connection, sign: i64) -> AppResult<Vec<Payment>> {
    let mut stmt = conn.prepare(
        "SELECT sevdesk_id, value_date, amount_cents * ?1, net_cents * ?1, party, purpose,
                COALESCE(user_counted, auto_counted)
           FROM sevdesk_transactions WHERE amount_cents * ?1 > 0
          ORDER BY value_date DESC, sevdesk_id DESC",
    )?;
    let rows = stmt.query_map([sign], |r| {
        let cents: i64 = r.get(2)?;
        let net: Option<i64> = r.get(3)?;
        Ok(Payment {
            id: r.get(0)?,
            date: r.get(1)?,
            cents,
            // Vorsteuer mindert eine Ausgabe nur, wenn ein Beleg sie ausweist.
            net_cents: net.unwrap_or(if sign > 0 { net_of(cents) } else { cents }),
            party: r.get(4)?,
            purpose: r.get(5)?,
            counted: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Holt alle Rechnungen, Ein- und Ausgänge aus SevDesk. Nur lesend.
#[tauri::command]
pub async fn sync_sevdesk_history(state: State<'_, AppState>) -> AppResult<SyncResult> {
    let client = client_from_keychain()?;
    let invoices = client.get_all("/Invoice", &[("embed", "contact")]).await?;
    let accounts = client.get_all("/CheckAccount", &[]).await?;
    let transactions = client.get_all("/CheckAccountTransaction", &[]).await?;
    let vouchers = client.get_all("/Voucher", &[]).await?;

    let invoices: Vec<InvoiceRow> = invoices.iter().filter_map(parse_invoice).collect();
    let payments = parse_payments(&accounts, &transactions, &vouchers);

    let mut conn = state.db.lock()?;
    store(&mut conn, &invoices, &payments)?;
    Ok(SyncResult {
        invoices: invoices.len(),
        receipts: payments.iter().filter(|p| p.cents > 0).count(),
        expenses: payments.iter().filter(|p| p.cents < 0).count(),
    })
}

#[tauri::command]
pub fn set_payment_counted(state: State<'_, AppState>, id: String, counted: bool) -> AppResult<()> {
    let conn = state.db.lock()?;
    let changed = conn.execute(
        "UPDATE sevdesk_transactions SET user_counted = ?2 WHERE sevdesk_id = ?1",
        params![id, counted],
    )?;
    if changed == 0 {
        return Err(AppError::NotFound("Diese Zahlung existiert nicht mehr".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rechnungsbezug_wird_im_verwendungszweck_erkannt() {
        for text in [
            "RE-26122",
            "RE 26121",
            "RE2508001",
            "Zahlung fur Rechnung RE-26123 07.12.2026",
            "Kundennr.: 1003 / Rechnungsnr.: RE-26103",
            "Invoice Number: 2511003",
            "2507001",
        ] {
            assert!(mentions_invoice(text), "{text}");
        }
        for text in ["", "Fehluberweisung", "Neuer Anzug", "PP.5487.PP/YYR1048097758926", "GG10454V9R", "MIETE RE 12"] {
            assert!(!mentions_invoice(text), "{text}");
        }
    }

    #[test]
    fn keine_doppelten_aus_offline_konten() {
        let accounts = [json!({"id":"1","type":"online"}), json!({"id":"2","type":"offline"})];
        let tx = |id: &str, account: &str, amount: Value, status: &str, purpose: &str| {
            json!({"id": id, "checkAccount": {"id": account}, "amount": amount, "status": status,
                   "valueDate": "2026-07-21T00:00:00+02:00", "paymtPurpose": purpose})
        };
        let rows = parse_payments(
            &accounts,
            &[
                tx("a", "1", json!("476"), "100", "RE-2607002"),
                tx("b", "2", json!("476"), "400", "Beleg RE-2607002"),
                tx("c", "2", json!(50.5), "400", "Bar"),
                tx("d", "1", json!("-20"), "100", "RE-2607002"),
                tx("e", "1", json!("6.13"), "100", ""),
                tx("f", "1", json!("80"), "300", "RE-2607002"),
            ],
            &[],
        );
        let got: Vec<_> = rows.iter().map(|r| (r.id.as_str(), r.cents, r.counted)).collect();
        assert_eq!(
            got,
            [
                ("a", 47600, true),
                ("c", 5050, true),
                ("d", -2000, false),
                ("e", 613, false),
                ("f", 8000, false)
            ]
        );
        assert_eq!(rows[0].date, "2026-07-21");
    }

    #[test]
    fn ausgaenge_zaehlen_mit_zuordnung_oder_beleg() {
        let tx = |id: &str, amount: &str, status: &str, party: &str| {
            json!({"id": id, "checkAccount": {"id": "1"}, "amount": amount, "status": status,
                   "valueDate": "2026-12-10T00:00:00+01:00", "payeePayerName": party})
        };
        let voucher = |kind: &str, status: &str, date: &str, net: &str, gross: &str| {
            json!({"creditDebit": kind, "status": status, "voucherDate": date,
                   "sumNet": net, "sumGross": gross})
        };
        let rows = parse_payments(
            &[json!({"id":"1","type":"online"})],
            &[
                tx("gleich hoch, ohne Zuordnung", "-119", "100", "Laden"),
                tx("zugeordnet", "-119", "400", "Hoster"),
                tx("zugeordnet ohne Beleg", "-50", "400", "Werkzeug"),
                tx("nur Beleg", "-23.80", "100", "Software"),
                tx("Beleg zu alt", "-10", "100", "Kiosk"),
                tx("Entwurf", "-11", "100", "Kiosk"),
                tx("Einnahmebeleg", "-12", "100", "Kiosk"),
                tx("privat", "-30", "300", "Hugo"),
                tx("Steuer", "-400", "400", "Finanzamt Musterstadt"),
            ],
            &[
                voucher("C", "1000", "2026-12-08", "100", "119"),
                voucher("C", "100", "2026-12-01", "20", "23.8"),
                voucher("C", "1000", "2026-08-01", "8.40", "10"),
                voucher("C", "50", "2026-12-10", "9.24", "11"),
                voucher("D", "1000", "2026-12-10", "10.08", "12"),
            ],
        );
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        store(&mut conn, &[], &rows).unwrap();
        assert!(list_receipts(&conn).unwrap().is_empty());
        let expenses = list_expenses(&conn).unwrap();
        assert_eq!(expenses.len(), 9, "nicht gezählte bleiben in der Liste");
        let mut counted: Vec<_> = expenses
            .iter()
            .filter(|p| p.counted)
            .map(|p| (p.id.as_str(), p.cents, p.net_cents))
            .collect();
        counted.sort();
        assert_eq!(
            counted,
            [
                ("nur Beleg", 2_380, 2_000),
                ("zugeordnet", 11_900, 10_000),
                ("zugeordnet ohne Beleg", 5_000, 5_000),
            ]
        );
    }

    #[test]
    fn storno_mindert_den_umsatz_und_mahnungen_fehlen() {
        let inv = |kind: &str, status: &str| {
            json!({"id":"1","invoiceType":kind,"status":status,"sumNet":"100",
                   "invoiceDate":"2026-10-06T02:00:00+02:00","contact":{"id":"9","surename":"Eva","familyname":"Berg"}})
        };
        let re = parse_invoice(&inv("RE", "1000")).unwrap();
        assert_eq!((re.net_cents, re.date.as_str()), (10_000, "2026-10-06"));
        assert_eq!(re.contact_name.as_deref(), Some("Eva Berg"));
        assert_eq!(parse_invoice(&inv("SR", "1000")).unwrap().net_cents, -10_000);
        assert!(parse_invoice(&inv("MA", "200")).is_none());
        assert!(parse_invoice(&inv("WKR", "100")).is_none());
        assert!(parse_invoice(&inv("RE", "50")).is_none());
    }

    #[test]
    fn manuelle_einordnung_uebersteht_den_abgleich() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        let row = || PaymentRow {
            id: "7".into(),
            date: "2026-04-28".into(),
            cents: 100,
            net_cents: None,
            party: None,
            purpose: None,
            counted: true,
        };
        store(&mut conn, &[], &[row()]).unwrap();
        conn.execute("UPDATE sevdesk_transactions SET user_counted = 0", []).unwrap();
        store(&mut conn, &[], &[row()]).unwrap();
        let list = list_receipts(&conn).unwrap();
        assert_eq!(list.len(), 1);
        assert!(!list[0].counted);
        assert!(last_sync(&conn).unwrap().is_some());
    }
}
