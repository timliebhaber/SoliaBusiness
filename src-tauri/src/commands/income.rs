use super::invoicing::{client_from_keychain, person_name, sv};
use super::now_utc;
use crate::commands::settings::{get_raw, put_raw};
use crate::error::{AppError, AppResult};
use crate::models::{Receipt, SyncResult};
use crate::state::AppState;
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

struct ReceiptRow {
    id: String,
    date: String,
    cents: i64,
    payer: Option<String>,
    purpose: Option<String>,
    counted: bool,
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

fn digit_runs(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_digit()).filter(|run| !run.is_empty())
}

/// Früheres Nummernschema „RE-2606001“: Jahr, Monat und dreistellige laufende
/// Nummer. Das heutige Schema („RE-26061“) füllt nie mit Nullen auf.
fn has_old_number(purpose: &str) -> bool {
    digit_runs(purpose).any(|run| {
        run.len() >= 7
            && run.as_bytes()[4] == b'0'
            && matches!(run[2..4].parse::<u32>(), Ok(1..=12))
    })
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

fn parse_receipts(accounts: &[Value], transactions: &[Value]) -> Vec<ReceiptRow> {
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

    transactions
        .iter()
        .filter_map(|t| {
            let amount = cents(t, "amount")?;
            let date = day(t, "valueDate")?;
            if amount <= 0 || (!is_online(t) && on_bank.contains(&(date.clone(), amount))) {
                return None;
            }
            let purpose = sv(t, "paymtPurpose");
            let status = sv(t, "status").and_then(|s| s.parse().ok()).unwrap_or(100);
            Some(ReceiptRow {
                id: sv(t, "id")?,
                date,
                cents: amount,
                payer: sv(t, "payeePayerName"),
                counted: counts_as_income(status, purpose.as_deref().unwrap_or("")),
                purpose,
            })
        })
        .collect()
}

/// Ersetzt den lokalen Spiegel in einer Transaktion. Von Hand gesetzte
/// Einordnungen der Eingänge bleiben erhalten.
fn store(conn: &mut Connection, invoices: &[InvoiceRow], receipts: &[ReceiptRow]) -> AppResult<()> {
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
            "SELECT sevdesk_id, user_counted FROM sevdesk_receipts WHERE user_counted IS NOT NULL",
        )?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            manual.push(row?);
        }
    }
    tx.execute("DELETE FROM sevdesk_receipts", [])?;
    for r in receipts {
        tx.execute(
            "INSERT INTO sevdesk_receipts
                (sevdesk_id, value_date, amount_cents, payer, purpose, auto_counted)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![r.id, r.date, r.cents, r.payer, r.purpose, r.counted],
        )?;
    }
    for (id, counted) in manual {
        tx.execute(
            "UPDATE sevdesk_receipts SET user_counted = ?2 WHERE sevdesk_id = ?1",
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

pub fn list_receipts(conn: &Connection) -> AppResult<Vec<Receipt>> {
    let mut stmt = conn.prepare(
        "SELECT sevdesk_id, value_date, amount_cents, payer, purpose,
                COALESCE(user_counted, auto_counted)
           FROM sevdesk_receipts ORDER BY value_date DESC, sevdesk_id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Receipt {
            id: r.get(0)?,
            date: r.get(1)?,
            cents: r.get(2)?,
            net_cents: net_of(r.get(2)?),
            payer: r.get(3)?,
            purpose: r.get(4)?,
            counted: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Nettoumsatz aus der Zeit, bevor Rechnungen in SevDesk geschrieben wurden:
/// Eingänge, deren Rechnung der Abgleich nicht kennt, als (Zahlungsmonat, Cent).
/// Erkannt am Zahlungsdatum vor der ersten Rechnung oder am alten Nummernschema.
/// Andere unbekannte Nummern (Zahlendreher, Doppelzahlung) sind kein Umsatz.
pub fn legacy_revenue(conn: &Connection) -> AppResult<Vec<(String, i64)>> {
    let first: Option<String> =
        conn.query_row("SELECT MIN(invoice_date) FROM sevdesk_invoices", [], |r| r.get(0))?;
    let Some(first) = first else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT invoice_number FROM sevdesk_invoices WHERE invoice_number IS NOT NULL
         UNION SELECT invoice_number FROM invoices WHERE invoice_number IS NOT NULL",
    )?;
    let known = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .map(|number| number.chars().filter(char::is_ascii_digit).collect::<String>())
        .filter(|digits| digits.len() >= 4)
        .collect::<Vec<_>>();

    Ok(list_receipts(conn)?
        .into_iter()
        .filter(|receipt| {
            let purpose = receipt.purpose.as_deref().unwrap_or("");
            // Banken hängen Text teils ohne Leerzeichen an die Nummer an.
            let is_known = digit_runs(purpose)
                .any(|run| known.iter().any(|number| run.starts_with(number.as_str())));
            receipt.counted && !is_known && (receipt.date < first || has_old_number(purpose))
        })
        .map(|receipt| (receipt.date[..7].to_string(), receipt.net_cents))
        .collect())
}

/// Holt alle Rechnungen und Zahlungseingänge aus SevDesk. Nur lesend.
#[tauri::command]
pub async fn sync_sevdesk_history(state: State<'_, AppState>) -> AppResult<SyncResult> {
    let client = client_from_keychain()?;
    let invoices = client.get_all("/Invoice", &[("embed", "contact")]).await?;
    let accounts = client.get_all("/CheckAccount", &[]).await?;
    let transactions = client.get_all("/CheckAccountTransaction", &[]).await?;

    let invoices: Vec<InvoiceRow> = invoices.iter().filter_map(parse_invoice).collect();
    let receipts = parse_receipts(&accounts, &transactions);

    let mut conn = state.db.lock()?;
    store(&mut conn, &invoices, &receipts)?;
    Ok(SyncResult {
        invoices: invoices.len(),
        receipts: receipts.len(),
    })
}

#[tauri::command]
pub fn set_receipt_counted(state: State<'_, AppState>, id: String, counted: bool) -> AppResult<()> {
    let conn = state.db.lock()?;
    let changed = conn.execute(
        "UPDATE sevdesk_receipts SET user_counted = ?2 WHERE sevdesk_id = ?1",
        params![id, counted],
    )?;
    if changed == 0 {
        return Err(AppError::NotFound("Dieser Eingang existiert nicht mehr".into()));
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
    fn nur_eingaenge_und_keine_doppelten_aus_offline_konten() {
        let accounts = [json!({"id":"1","type":"online"}), json!({"id":"2","type":"offline"})];
        let tx = |id: &str, account: &str, amount: Value, status: &str, purpose: &str| {
            json!({"id": id, "checkAccount": {"id": account}, "amount": amount, "status": status,
                   "valueDate": "2026-07-21T00:00:00+02:00", "paymtPurpose": purpose})
        };
        let rows = parse_receipts(
            &accounts,
            &[
                tx("a", "1", json!("476"), "100", "RE-2607002"),
                tx("b", "2", json!("476"), "400", "Beleg RE-2607002"),
                tx("c", "2", json!(50.5), "400", "Bar"),
                tx("d", "1", json!("-20"), "100", "RE-2607002"),
                tx("e", "1", json!("6.13"), "100", ""),
                tx("f", "1", json!("80"), "300", "RE-2607002"),
            ],
        );
        let got: Vec<_> = rows.iter().map(|r| (r.id.as_str(), r.cents, r.counted)).collect();
        assert_eq!(
            got,
            [("a", 47600, true), ("c", 5050, true), ("e", 613, false), ("f", 8000, false)]
        );
        assert_eq!(rows[0].date, "2026-07-21");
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
    fn alte_zahlungen_zaehlen_als_umsatz_aber_zahlendreher_nicht() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        let invoice = InvoiceRow {
            id: "1".into(),
            contact_id: None,
            contact_name: None,
            number: Some("RE-26073".into()),
            status: "1000".into(),
            date: "2026-07-28".into(),
            net_cents: 35_000,
        };
        let row = |id: &str, date: &str, purpose: &str, counted: bool| ReceiptRow {
            id: id.into(),
            date: date.into(),
            cents: 11_900,
            payer: None,
            purpose: Some(purpose.into()),
            counted,
        };
        store(
            &mut conn,
            &[invoice],
            &[
                row("a", "2026-05-14", "RE-2605002", true),
                row("b", "2026-05-15", "Fehlüberweisung", false),
                row("c", "2026-07-31", "RE 26073", true),
                row("d", "2026-08-19", "Rechnungsnr.: RE-2606001", true),
                row("e", "2026-09-03", "RE-26901", true),
            ],
        )
        .unwrap();
        let mut got = legacy_revenue(&conn).unwrap();
        got.sort();
        assert_eq!(got, [("2026-05".to_string(), 10_000), ("2026-08".to_string(), 10_000)]);
    }

    #[test]
    fn manuelle_einordnung_uebersteht_den_abgleich() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        let row = || ReceiptRow {
            id: "7".into(),
            date: "2026-04-28".into(),
            cents: 100,
            payer: None,
            purpose: None,
            counted: true,
        };
        store(&mut conn, &[], &[row()]).unwrap();
        conn.execute("UPDATE sevdesk_receipts SET user_counted = 0", []).unwrap();
        store(&mut conn, &[], &[row()]).unwrap();
        let list = list_receipts(&conn).unwrap();
        assert_eq!(list.len(), 1);
        assert!(!list[0].counted);
        assert!(last_sync(&conn).unwrap().is_some());
    }
}
