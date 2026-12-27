use super::now_utc;
use crate::commands::settings::{load as load_settings, put_raw, AppSettings};
use crate::error::{AppError, AppResult};
use crate::keychain;
use crate::models::{InvoicePosition, InvoicePreview, InvoiceRecord, InvoiceResult};
use crate::sevdesk::{SevDesk, WEB_BASE};
use crate::state::AppState;
use chrono::{Datelike, Local, NaiveDate};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use tauri::State;

// ------------------------------------------------------------ Vorschau (lokal)

struct RawEntry {
    id: i64,
    task_id: Option<i64>,
    task_title: Option<String>,
    minutes: i64,
}

fn round_up(minutes: i64, increment: i64) -> i64 {
    if increment <= 1 {
        return minutes;
    }
    ((minutes + increment - 1) / increment) * increment
}

fn hours_of(minutes: i64) -> f64 {
    // Zwei Nachkommastellen, damit unsere Summe exakt der entspricht,
    // die SevDesk aus Menge × Preis errechnet.
    ((minutes as f64 / 60.0) * 100.0).round() / 100.0
}

/// Abgerechnete Minuten, Stunden und Nettobetrag einer Position. Vorschau,
/// SevDesk-Entwurf und alle Übersichten rechnen hierüber, damit überall
/// derselbe Betrag steht.
fn position_amount(minutes: i64, increment: i64, rate_cents: i64) -> (i64, f64, i64) {
    let billed = round_up(minutes, increment);
    let hours = hours_of(billed);
    let net = (hours * rate_cents as f64).round() as i64;
    (billed, hours, net)
}

/// Unabgerechneter Nettobetrag je Kunde — so, wie ihn die nächste Rechnung
/// ausweisen würde: je Aufgabe auf die Taktung aufgerundet, Stunden auf zwei
/// Stellen. Kunden ohne Stundensatz fehlen in der Map.
pub fn unbilled_cents_by_customer(conn: &Connection) -> AppResult<HashMap<i64, i64>> {
    net_by_customer(conn, true, None)
}

/// Verdienst je Kunde seit `from`: erfasste Zeit mal Stundensatz, egal ob schon
/// abgerechnet. Rechnet wie die Rechnung, damit die Beträge zusammenpassen.
pub fn earned_cents_by_customer(
    conn: &Connection,
    from: NaiveDate,
) -> AppResult<HashMap<i64, i64>> {
    net_by_customer(conn, false, Some(from))
}

fn net_by_customer(
    conn: &Connection,
    only_unbilled: bool,
    from: Option<NaiveDate>,
) -> AppResult<HashMap<i64, i64>> {
    let increment = load_settings(conn)?.billing_increment_minutes;
    let mut stmt = conn.prepare(
        "SELECT e.customer_id, c.hourly_rate_cents, COALESCE(SUM(e.duration_minutes),0)
           FROM time_entries e
           JOIN customers c ON c.id = e.customer_id
          WHERE e.end_time IS NOT NULL AND c.hourly_rate_cents IS NOT NULL
            AND (?1 = 0 OR e.invoiced = 0)
            AND (?2 IS NULL OR date(e.start_time,'localtime') >= ?2)
          GROUP BY e.customer_id, e.task_id",
    )?;
    let rows = stmt.query_map(params![only_unbilled, from.map(|d| d.to_string())], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (customer_id, rate, minutes) = row?;
        let net = if minutes > 0 {
            position_amount(minutes, increment, rate).2
        } else {
            0
        };
        *out.entry(customer_id).or_insert(0) += net;
    }
    Ok(out)
}

/// `selection` enthält die Aufgaben-IDs, die als Position auf die Rechnung
/// sollen (`None` = Zeit ohne Aufgabe, „Sonstige Leistungen“), in der
/// gewünschten Reihenfolge. Alles andere landet in `available`.
fn build_preview(
    conn: &Connection,
    customer_id: i64,
    selection: &[Option<i64>],
) -> AppResult<InvoicePreview> {
    let customer = crate::commands::customers::fetch(conn, customer_id)?;
    let settings = load_settings(conn)?;

    let mut stmt = conn.prepare(
        "SELECT e.id, e.task_id, t.title, e.duration_minutes
           FROM time_entries e
           LEFT JOIN tasks t ON t.id = e.task_id
          WHERE e.customer_id = ?1 AND e.invoiced = 0 AND e.end_time IS NOT NULL
          ORDER BY e.start_time ASC",
    )?;
    let rows = stmt.query_map(params![customer_id], |r| {
        Ok(RawEntry {
            id: r.get(0)?,
            task_id: r.get(1)?,
            task_title: r.get(2)?,
            minutes: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
        })
    })?;

    // Gruppierung nach Aufgabe, Reihenfolge des ersten Auftretens.
    let mut order: Vec<Option<i64>> = Vec::new();
    let mut groups: HashMap<Option<i64>, (String, Vec<RawEntry>)> = HashMap::new();
    for row in rows {
        let entry = row?;
        let key = entry.task_id;
        let label = entry
            .task_title
            .clone()
            .unwrap_or_else(|| "Sonstige Leistungen".to_string());
        let bucket = groups.entry(key).or_insert_with(|| {
            order.push(key);
            (label, Vec::new())
        });
        bucket.1.push(entry);
    }
    drop(stmt);

    let increment = settings.billing_increment_minutes;
    let rate = customer.hourly_rate_cents;

    let mut all: Vec<InvoicePosition> = Vec::new();

    for key in order {
        let Some((label, entries)) = groups.remove(&key) else {
            continue;
        };
        let minutes: i64 = entries.iter().map(|e| e.minutes).sum();
        if minutes == 0 {
            continue;
        }
        let unit = rate.unwrap_or(0);
        let (billed, hours, net) = position_amount(minutes, increment, unit);

        let name = settings
            .position_name_template
            .replace("{task}", &label)
            .replace("{customer}", &customer.name);

        all.push(InvoicePosition {
            task_id: key,
            name: if name.trim().is_empty() { label } else { name },
            minutes,
            billed_minutes: billed,
            hours,
            unit_price_cents: unit,
            net_cents: net,
            time_entry_ids: entries.iter().map(|e| e.id).collect(),
        });
    }

    let mut positions: Vec<InvoicePosition> = Vec::new();
    for key in selection {
        if positions.iter().any(|p| p.task_id == *key) {
            continue;
        }
        if let Some(index) = all.iter().position(|p| p.task_id == *key) {
            positions.push(all.remove(index));
        }
    }
    let available = all;
    let net_total_cents: i64 = positions.iter().map(|p| p.net_cents).sum();
    let total_minutes: i64 = positions.iter().map(|p| p.billed_minutes).sum();

    // Aufgaben ohne offene Zeit erzeugen keine Position — sie werden deshalb
    // auch nicht automatisch als abgerechnet markiert.
    let mut stmt = conn.prepare(
        "SELECT t.title FROM tasks t
          WHERE t.customer_id = ?1 AND t.invoiced = 0 AND t.status = 'done'
            AND NOT EXISTS (SELECT 1 FROM time_entries e
                             WHERE e.task_id = t.id AND e.invoiced = 0 AND e.end_time IS NOT NULL)
          ORDER BY t.completed_at DESC LIMIT 50",
    )?;
    let tasks_without_time: Vec<String> = stmt
        .query_map(params![customer_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let mut blockers = Vec::new();
    if customer.archived {
        blockers.push("Der Kunde ist archiviert.".to_string());
    }
    if rate.is_none() {
        blockers.push("Für diesen Kunden ist kein Stundensatz hinterlegt.".to_string());
    } else if rate == Some(0) {
        blockers.push("Der Stundensatz ist 0 €.".to_string());
    }
    if positions.is_empty() {
        blockers.push(if available.is_empty() {
            "Es liegt keine unabgerechnete Zeit vor.".to_string()
        } else {
            "Es ist keine Aufgabe als Position gewählt.".to_string()
        });
    }
    if customer.sevdesk_contact_id.is_none() {
        blockers.push("Der Kunde ist noch keinem SevDesk-Kontakt zugeordnet.".to_string());
    }

    let tax_total_cents = (net_total_cents as f64 * settings.tax_rate / 100.0).round() as i64;

    Ok(InvoicePreview {
        customer_id,
        customer_name: customer.name,
        hourly_rate_cents: rate,
        sevdesk_contact_id: customer.sevdesk_contact_id,
        positions,
        available,
        net_total_cents,
        total_minutes,
        tax_rate: settings.tax_rate,
        tax_total_cents,
        gross_total_cents: net_total_cents + tax_total_cents,
        tasks_without_time,
        blockers,
    })
}

#[tauri::command]
pub fn invoice_preview(
    state: State<'_, AppState>,
    customer_id: i64,
    selection: Vec<Option<i64>>,
) -> AppResult<InvoicePreview> {
    let conn = state.db.lock()?;
    build_preview(&conn, customer_id, &selection)
}

#[tauri::command]
pub fn list_invoices(state: State<'_, AppState>) -> AppResult<Vec<InvoiceRecord>> {
    let conn = state.db.lock()?;
    let mut stmt = conn.prepare(
        "SELECT CAST(i.id AS TEXT), c.name, i.sevdesk_invoice_id,
                COALESCE(i.invoice_number, s.invoice_number),
                COALESCE(s.net_cents, i.net_total_cents), i.minutes,
                COALESCE(s.status, i.status), i.created_at AS at
           FROM invoices i JOIN customers c ON c.id = i.customer_id
           LEFT JOIN sevdesk_invoices s ON s.sevdesk_id = i.sevdesk_invoice_id
         UNION ALL
         SELECT 'sevdesk-' || s.sevdesk_id, COALESCE(s.contact_name, '—'), s.sevdesk_id,
                s.invoice_number, s.net_cents, NULL, s.status, s.invoice_date
           FROM sevdesk_invoices s
          WHERE NOT EXISTS (SELECT 1 FROM invoices i WHERE i.sevdesk_invoice_id = s.sevdesk_id)
          ORDER BY at DESC LIMIT 200",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(InvoiceRecord {
            id: r.get(0)?,
            customer_name: r.get(1)?,
            sevdesk_invoice_id: r.get(2)?,
            invoice_number: r.get(3)?,
            net_total_cents: r.get(4)?,
            minutes: r.get(5)?,
            status: r.get(6)?,
            created_at: r.get(7)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

// ----------------------------------------------------- SevDesk (Netzwerk)

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SevdeskStatus {
    pub connected: bool,
    pub user_name: Option<String>,
    pub bookkeeping_version: Option<String>,
    pub tax_mode: String,
    pub contact_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SevdeskContact {
    pub id: String,
    pub label: String,
    pub customer_number: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContactLink {
    pub customer_id: i64,
    pub contact_id: String,
}

struct Meta {
    contact_person_id: String,
    unity_id: String,
    use_tax_rule: bool,
}

/// Liest ein Feld als String, egal ob SevDesk es als Zahl oder String liefert.
pub(super) fn sv(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(super) fn client_from_keychain() -> AppResult<SevDesk> {
    SevDesk::new(keychain::read_token()?)
}

fn contact_label(c: &Value) -> String {
    let org = sv(c, "name");
    let person = match (sv(c, "surename"), sv(c, "familyname")) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        _ => None,
    };
    match (org, person) {
        (Some(o), Some(p)) => format!("{o} ({p})"),
        (Some(o), None) => o,
        (None, Some(p)) => p,
        (None, None) => format!("Kontakt #{}", sv(c, "id").unwrap_or_default()),
    }
}

async fn resolve_meta(
    state: &State<'_, AppState>,
    client: &SevDesk,
    settings: &AppSettings,
) -> AppResult<Meta> {
    let mut contact_person_id = settings.contact_person_id.clone();
    let mut unity_id = settings.unity_id.clone();
    let mut version = settings.bookkeeping_version.clone();

    if contact_person_id.is_none() {
        let users: Vec<Value> = client.get("/SevUser", &[("limit", "1")]).await?;
        contact_person_id = users.first().and_then(|u| sv(u, "id"));
    }

    if unity_id.is_none() {
        let unities: Vec<Value> = client.get("/Unity", &[("limit", "200")]).await?;
        // Stunden-Einheit über den Übersetzungscode finden, Sprache egal.
        unity_id = unities
            .iter()
            .find(|u| {
                sv(u, "translationCode")
                    .map(|c| c.to_uppercase().contains("HOUR"))
                    .unwrap_or(false)
            })
            .or_else(|| {
                unities.iter().find(|u| {
                    matches!(
                        sv(u, "name").as_deref(),
                        Some("Std.") | Some("Stunde") | Some("h") | Some("Stunden")
                    )
                })
            })
            .and_then(|u| sv(u, "id"));
    }

    let use_tax_rule = match settings.tax_mode.as_str() {
        "tax_rule" => true,
        "tax_type" => false,
        _ => {
            if version.is_none() {
                let info: Value = client.get("/Tools/bookkeepingSystemVersion", &[]).await?;
                version = info
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
            }
            version.as_deref().map(|v| v.starts_with('2')).unwrap_or(false)
        }
    };

    let contact_person_id = contact_person_id.ok_or_else(|| {
        AppError::SevDesk(
            "SevDesk hat keinen Benutzer zurückgegeben, der als Ansprechpartner dienen kann."
                .into(),
        )
    })?;
    // Ohne passende Einheit lieber „Stück“ als gar keine Rechnung.
    let unity_id = unity_id.unwrap_or_else(|| "1".to_string());

    {
        let conn = state.db.lock()?;
        put_raw(&conn, "sevdesk.contact_person_id", &contact_person_id)?;
        put_raw(&conn, "sevdesk.unity_id", &unity_id)?;
        if let Some(v) = &version {
            put_raw(&conn, "sevdesk.bookkeeping_version", v)?;
        }
    }

    Ok(Meta {
        contact_person_id,
        unity_id,
        use_tax_rule,
    })
}

#[tauri::command]
pub async fn sevdesk_status(state: State<'_, AppState>) -> AppResult<SevdeskStatus> {
    let settings = {
        let conn = state.db.lock()?;
        load_settings(&conn)?
    };
    let client = client_from_keychain()?;

    let users: Vec<Value> = client.get("/SevUser", &[("limit", "1")]).await?;
    let user_name = users
        .first()
        .and_then(|u| sv(u, "fullname").or_else(|| sv(u, "username")));

    let version = match settings.bookkeeping_version.clone() {
        Some(v) => Some(v),
        None => {
            let info: Value = client.get("/Tools/bookkeepingSystemVersion", &[]).await?;
            info.get("version")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }
    };

    let contacts: Vec<Value> = client.get("/Contact", &[("limit", "1000")]).await?;

    {
        let conn = state.db.lock()?;
        if let Some(v) = &version {
            put_raw(&conn, "sevdesk.bookkeeping_version", v)?;
        }
    }

    let tax_mode = match settings.tax_mode.as_str() {
        "tax_rule" => "tax_rule",
        "tax_type" => "tax_type",
        _ if version.as_deref().map(|v| v.starts_with('2')).unwrap_or(false) => "tax_rule",
        _ => "tax_type",
    };

    Ok(SevdeskStatus {
        connected: true,
        user_name,
        bookkeeping_version: version,
        tax_mode: tax_mode.to_string(),
        contact_count: contacts.len(),
    })
}

#[tauri::command]
pub async fn sevdesk_list_contacts(search: Option<String>) -> AppResult<Vec<SevdeskContact>> {
    let client = client_from_keychain()?;
    let contacts: Vec<Value> = client
        .get("/Contact", &[("limit", "1000"), ("depth", "1")])
        .await?;

    let needle = search
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());

    let mut out: Vec<SevdeskContact> = contacts
        .iter()
        .filter_map(|c| {
            let id = sv(c, "id")?;
            let label = contact_label(c);
            Some(SevdeskContact {
                id,
                customer_number: sv(c, "customerNumber"),
                label,
            })
        })
        .filter(|c| match &needle {
            Some(n) => c.label.to_lowercase().contains(n),
            None => true,
        })
        .collect();
    out.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    Ok(out)
}

#[tauri::command]
pub fn sevdesk_link_customer(state: State<'_, AppState>, link: ContactLink) -> AppResult<()> {
    let id = link.contact_id.trim();
    if id.is_empty() {
        return Err(AppError::Validation("Es wurde kein Kontakt gewählt".into()));
    }
    let conn = state.db.lock()?;
    let changed = conn.execute(
        "UPDATE customers SET sevdesk_contact_id = ?2 WHERE id = ?1",
        params![link.customer_id, id],
    )?;
    if changed == 0 {
        return Err(AppError::NotFound("Dieser Kunde existiert nicht".into()));
    }
    Ok(())
}

#[tauri::command]
pub fn sevdesk_unlink_customer(state: State<'_, AppState>, customer_id: i64) -> AppResult<()> {
    let conn = state.db.lock()?;
    conn.execute(
        "UPDATE customers SET sevdesk_contact_id = NULL WHERE id = ?1",
        params![customer_id],
    )?;
    Ok(())
}

/// Legt den Kunden als neuen Kontakt in SevDesk an und verknüpft ihn.
#[tauri::command]
pub async fn sevdesk_create_contact(
    state: State<'_, AppState>,
    customer_id: i64,
) -> AppResult<SevdeskContact> {
    let customer = {
        let conn = state.db.lock()?;
        crate::commands::customers::fetch(&conn, customer_id)?
    };
    if customer.sevdesk_contact_id.is_some() {
        return Err(AppError::Conflict(
            "Dieser Kunde ist bereits mit einem SevDesk-Kontakt verknüpft".into(),
        ));
    }

    // Kategorie 3 = Kunde.
    let mut payload = json!({
        "objectName": "Contact",
        "mapAll": true,
        "category": { "id": 3, "objectName": "Category" }
    });

    match customer.company.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        Some(company) => {
            payload["name"] = json!(company);
        }
        None => {
            // SevDesk verlangt bei Privatpersonen Vor- und Nachname.
            let mut parts = customer.name.trim().splitn(2, ' ');
            let first = parts.next().unwrap_or("").to_string();
            let last = parts.next().unwrap_or("").trim().to_string();
            if last.is_empty() {
                payload["name"] = json!(customer.name);
            } else {
                payload["surename"] = json!(first);
                payload["familyname"] = json!(last);
            }
        }
    }

    let client = client_from_keychain()?;
    let created: Value = client.post("/Contact", &payload).await?;
    let id = sv(&created, "id").ok_or_else(|| {
        AppError::SevDesk("SevDesk hat den neuen Kontakt ohne ID zurückgegeben".into())
    })?;

    {
        let conn = state.db.lock()?;
        conn.execute(
            "UPDATE customers SET sevdesk_contact_id = ?2 WHERE id = ?1",
            params![customer_id, id],
        )?;
    }

    Ok(SevdeskContact {
        label: contact_label(&created),
        customer_number: sv(&created, "customerNumber"),
        id,
    })
}

/// Empfängeradresse, wie sie im Adressfeld der Rechnung steht.
struct Recipient {
    address: String,
    country_id: Option<String>,
    /// `false`, wenn SevDesk zum Kontakt keine Postanschrift kennt.
    complete: bool,
}

pub(super) fn person_name(contact: &Value) -> Option<String> {
    match (sv(contact, "surename"), sv(contact, "familyname")) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        _ => None,
    }
}

/// Bevorzugt eine als Rechnungsadresse kategorisierte Anschrift, sonst die
/// erste mit Straße oder Ort.
fn pick_address(addresses: &[Value]) -> Option<&Value> {
    let has_content = |a: &&Value| sv(a, "street").is_some() || sv(a, "city").is_some();
    addresses
        .iter()
        .filter(has_content)
        .find(|a| {
            a.get("category")
                .and_then(|c| sv(c, "name"))
                .map(|n| {
                    let n = n.to_lowercase();
                    n.contains("rechnung") || n.contains("invoice")
                })
                .unwrap_or(false)
        })
        .or_else(|| addresses.iter().find(has_content))
}

/// Mehrzeiliger Adressblock: Name, Straße, PLZ Ort und — nur außerhalb
/// Deutschlands — das Land.
fn format_recipient(contact: &Value, address: Option<&Value>, fallback_name: &str) -> Recipient {
    let mut lines: Vec<String> = Vec::new();

    let name = address
        .and_then(|a| sv(a, "name"))
        .or_else(|| sv(contact, "name"))
        .or_else(|| person_name(contact))
        .unwrap_or_else(|| fallback_name.to_string());
    lines.push(name);
    if let Some(a) = address {
        for key in ["name2", "name3", "name4"] {
            if let Some(extra) = sv(a, key) {
                lines.push(extra);
            }
        }
    }

    let mut country_id = None;
    if let Some(a) = address {
        if let Some(street) = sv(a, "street") {
            lines.extend(street.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
        }
        let place = [sv(a, "zip"), sv(a, "city")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        if !place.is_empty() {
            lines.push(place);
        }
        if let Some(country) = a.get("country") {
            country_id = sv(country, "id");
            // Ohne eingebettetes Land kennen wir nur die ID; 1 ist Deutschland.
            let domestic = match sv(country, "code") {
                Some(code) => code.eq_ignore_ascii_case("de"),
                None => country_id.as_deref().map_or(true, |id| id == "1"),
            };
            if !domestic {
                if let Some(label) = sv(country, "name") {
                    lines.push(label);
                }
            }
        }
    }

    Recipient {
        address: lines.join("\n"),
        country_id,
        complete: address.is_some(),
    }
}

async fn fetch_recipient(client: &SevDesk, contact_id: &str, fallback_name: &str) -> AppResult<Recipient> {
    let contacts: Vec<Value> = client.get(&format!("/Contact/{contact_id}"), &[]).await?;
    let contact = contacts.into_iter().next().unwrap_or(Value::Null);
    let addresses: Vec<Value> = client
        .get(
            "/ContactAddress",
            &[
                ("contact[id]", contact_id),
                ("contact[objectName]", "Contact"),
                ("embed", "country,category"),
                ("limit", "50"),
            ],
        )
        .await?;
    Ok(format_recipient(&contact, pick_address(&addresses), fallback_name))
}

// ------------------------------------------------------- Rechnungsnummern

/// Rechnungsnummern haben die Form RE-JJMM#, # beginnt jeden Monat bei 1.
fn number_prefix(date: NaiveDate) -> String {
    format!("RE-{}", date.format("%y%m"))
}

fn sequence_of(number: &str, prefix: &str) -> Option<u32> {
    let rest = number.trim().strip_prefix(prefix)?;
    if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Nächste freie Nummer des laufenden Monats. Berücksichtigt lokal angelegte
/// Rechnungen und alles, was in SevDesk bereits mit diesem Präfix existiert,
/// und prüft den Kandidaten vor der Vergabe noch einmal exakt bei SevDesk.
async fn next_invoice_number(
    state: &State<'_, AppState>,
    client: &SevDesk,
    today: NaiveDate,
) -> AppResult<String> {
    let prefix = number_prefix(today);
    let mut highest = 0u32;

    {
        let conn = state.db.lock()?;
        let mut stmt =
            conn.prepare("SELECT invoice_number FROM invoices WHERE invoice_number LIKE ?1")?;
        let rows = stmt.query_map(params![format!("{prefix}%")], |r| r.get::<_, String>(0))?;
        for row in rows {
            if let Some(n) = sequence_of(&row?, &prefix) {
                highest = highest.max(n);
            }
        }
    }

    // Rechnungen des Monats (mit einem Tag Puffer für Zeitzonen) aus SevDesk.
    let first = today.with_day(1).unwrap_or(today);
    let next_month = if first.month() == 12 {
        NaiveDate::from_ymd_opt(first.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1)
    }
    .unwrap_or(first);
    let ts = |d: NaiveDate| d.and_hms_opt(0, 0, 0).map(|t| t.and_utc().timestamp()).unwrap_or(0);
    let start = (ts(first) - 86_400).to_string();
    let end = (ts(next_month) + 86_400).to_string();
    let existing: Vec<Value> = client
        .get(
            "/Invoice",
            &[("startDate", &start), ("endDate", &end), ("limit", "1000")],
        )
        .await?;
    for invoice in &existing {
        if let Some(n) = sv(invoice, "invoiceNumber").and_then(|v| sequence_of(&v, &prefix)) {
            highest = highest.max(n);
        }
    }

    let mut candidate = highest + 1;
    for _ in 0..50 {
        let number = format!("{prefix}{candidate}");
        let matches: Vec<Value> = client
            .get("/Invoice", &[("invoiceNumber", &number), ("limit", "10")])
            .await?;
        let taken = matches
            .iter()
            .any(|i| sv(i, "invoiceNumber").as_deref() == Some(number.as_str()));
        if !taken {
            return Ok(number);
        }
        candidate += 1;
    }
    Err(AppError::SevDesk(format!(
        "Keine freie Rechnungsnummer mit dem Präfix {prefix} gefunden."
    )))
}

fn build_payload(
    preview: &InvoicePreview,
    settings: &AppSettings,
    meta: &Meta,
    contact_id: &str,
    recipient: &Recipient,
    invoice_number: &str,
    date: NaiveDate,
) -> Value {
    let today = date.format("%d.%m.%Y").to_string();

    let mut invoice = json!({
        "objectName": "Invoice",
        "mapAll": true,
        "invoiceType": "RE",
        // 100 = Entwurf. Es wird bewusst nichts automatisch versendet.
        "status": "100",
        "currency": "EUR",
        "invoiceDate": today,
        "deliveryDate": today,
        "invoiceNumber": invoice_number,
        "header": format!("Rechnung Nr. {invoice_number}"),
        "address": recipient.address,
        "headText": settings.invoice_head_text,
        "footText": settings.invoice_foot_text,
        "timeToPay": settings.time_to_pay_days,
        "discount": 0,
        "smallSettlement": 0,
        "showNet": "1",
        "taxRate": settings.tax_rate,
        "taxText": settings.tax_text,
        "contact": { "id": contact_id, "objectName": "Contact" },
        "contactPerson": { "id": meta.contact_person_id, "objectName": "SevUser" }
    });

    if let Some(country) = &recipient.country_id {
        invoice["addressCountry"] = json!({ "id": country, "objectName": "StaticCountry" });
    }

    // Buchhaltungsversion 2.x kennt taxType nicht mehr, sondern taxRule.
    if meta.use_tax_rule {
        invoice["taxRule"] = json!({ "id": settings.tax_rule_id, "objectName": "TaxRule" });
    } else {
        invoice["taxType"] = json!(settings.tax_type);
    }

    let positions: Vec<Value> = preview
        .positions
        .iter()
        .map(|p| {
            json!({
                "objectName": "InvoicePos",
                "mapAll": true,
                "quantity": p.hours,
                "price": p.unit_price_cents as f64 / 100.0,
                "name": p.name,
                "unity": { "id": meta.unity_id, "objectName": "Unity" },
                "taxRate": settings.tax_rate
            })
        })
        .collect();

    json!({
        "invoice": invoice,
        "invoicePosSave": positions,
        "invoicePosDelete": null,
        "discountSave": null,
        "discountDelete": null
    })
}

/// Markiert alles in genau einer Transaktion: entweder sind Rechnungssatz,
/// Zeiteinträge und Aufgaben gemeinsam markiert — oder nichts davon.
fn mark_invoiced(
    conn: &mut Connection,
    preview: &InvoicePreview,
    sevdesk_invoice_id: &str,
    invoice_number: Option<&str>,
) -> AppResult<(usize, usize)> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO invoices (customer_id, sevdesk_invoice_id, invoice_number,
                               net_total_cents, minutes, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'draft_created', ?6)",
        params![
            preview.customer_id,
            sevdesk_invoice_id,
            invoice_number,
            preview.net_total_cents,
            preview.total_minutes,
            now_utc()
        ],
    )?;
    let invoice_row_id = tx.last_insert_rowid();

    let mut entries = 0usize;
    let mut tasks = 0usize;

    for position in &preview.positions {
        for entry_id in &position.time_entry_ids {
            tx.execute(
                "UPDATE time_entries SET invoiced = 1 WHERE id = ?1 AND invoiced = 0",
                params![entry_id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO invoice_items (invoice_id, kind, ref_id)
                 VALUES (?1, 'time_entry', ?2)",
                params![invoice_row_id, entry_id],
            )?;
            entries += 1;
        }
        if let Some(task_id) = position.task_id {
            tx.execute(
                // Abgerechnete Aufgaben werden archiviert — außer es läuft noch
                // ein Timer darauf, dann bleibt sie für diesen buchbar.
                "UPDATE tasks SET invoiced = 1,
                        archived = CASE WHEN EXISTS (SELECT 1 FROM time_entries
                                         WHERE task_id = ?1 AND end_time IS NULL)
                                        THEN archived ELSE 1 END
                  WHERE id = ?1",
                params![task_id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO invoice_items (invoice_id, kind, ref_id)
                 VALUES (?1, 'task', ?2)",
                params![invoice_row_id, task_id],
            )?;
            tasks += 1;
        }
    }

    tx.commit()?;
    Ok((entries, tasks))
}

#[tauri::command]
pub async fn create_sevdesk_invoice(
    state: State<'_, AppState>,
    customer_id: i64,
    selection: Vec<Option<i64>>,
) -> AppResult<InvoiceResult> {
    let (preview, settings) = {
        let conn = state.db.lock()?;
        (build_preview(&conn, customer_id, &selection)?, load_settings(&conn)?)
    };

    if !preview.blockers.is_empty() {
        return Err(AppError::Validation(format!(
            "Rechnung nicht möglich: {}",
            preview.blockers.join(" ")
        )));
    }
    let contact_id = preview
        .sevdesk_contact_id
        .clone()
        .ok_or_else(|| AppError::Validation("Kein SevDesk-Kontakt verknüpft".into()))?;

    let client = client_from_keychain()?;
    let meta = resolve_meta(&state, &client, &settings).await?;
    let today = Local::now().date_naive();
    let recipient = fetch_recipient(&client, &contact_id, &preview.customer_name).await?;
    let number = next_invoice_number(&state, &client, today).await?;
    let payload = build_payload(&preview, &settings, &meta, &contact_id, &recipient, &number, today);

    let created: Value = client.post("/Invoice/Factory/saveInvoice", &payload).await?;
    let invoice = created.get("invoice").unwrap_or(&created);

    let sevdesk_invoice_id = sv(invoice, "id").ok_or_else(|| {
        AppError::SevDesk(
            "SevDesk hat die Rechnung ohne ID bestätigt. Bitte im SevDesk-Konto nachsehen, \
             ob ein Entwurf angelegt wurde."
                .into(),
        )
    })?;
    let invoice_number = sv(invoice, "invoiceNumber").or(Some(number));

    // Ab hier existiert die Rechnung bereits bei SevDesk. Scheitert das lokale
    // Markieren, darf das nicht als „nichts passiert“ durchgehen.
    let (marked_time_entries, marked_tasks) = {
        let mut conn = state.db.lock()?;
        mark_invoiced(
            &mut conn,
            &preview,
            &sevdesk_invoice_id,
            invoice_number.as_deref(),
        )
        .map_err(|e| {
            AppError::Conflict(format!(
                "Der Rechnungsentwurf {} wurde in SevDesk angelegt, konnte aber lokal nicht als \
                 abgerechnet markiert werden ({e}). Bitte den Entwurf in SevDesk prüfen und die \
                 Einträge von Hand als abgerechnet setzen, sonst tauchen sie erneut auf.",
                invoice_number
                    .clone()
                    .unwrap_or_else(|| format!("#{sevdesk_invoice_id}"))
            ))
        })?
    };

    Ok(InvoiceResult {
        sevdesk_url: format!("{WEB_BASE}/fi/edit/type/RE/id/{sevdesk_invoice_id}"),
        invoice_number,
        sevdesk_invoice_id,
        net_total_cents: preview.net_total_cents,
        positions: preview.positions.len(),
        marked_time_entries,
        marked_tasks,
        warnings: if recipient.complete {
            Vec::new()
        } else {
            vec![format!(
                "Zum SevDesk-Kontakt ist keine Anschrift hinterlegt — im Entwurf steht nur der \
                 Name „{}“. Bitte die Adresse in SevDesk ergänzen.",
                recipient.address
            )]
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{
        format_recipient, hours_of, number_prefix, pick_address, position_amount, round_up,
        sequence_of,
    };
    use chrono::NaiveDate;
    use serde_json::json;

    #[test]
    fn rechnungsnummer_folgt_dem_monatsschema() {
        let nov = NaiveDate::from_ymd_opt(2026, 11, 4).unwrap();
        assert_eq!(number_prefix(nov), "RE-2611");
        assert_eq!(sequence_of("RE-26111", "RE-2611"), Some(1));
        assert_eq!(sequence_of("RE-261112", "RE-2611"), Some(12));
        assert_eq!(sequence_of("RE-2611", "RE-2611"), None);
        assert_eq!(sequence_of("RE-2611-3", "RE-2611"), None);
        assert_eq!(sequence_of("RE-1001", "RE-2611"), None);
    }

    #[test]
    fn adresse_wird_mehrzeilig_aufgebaut() {
        let contact = json!({ "id": "5", "name": "Muster GmbH" });
        let addresses = vec![
            json!({ "street": "Lagerweg 1", "zip": "10115", "city": "Berlin",
                    "category": { "id": 47, "name": "Arbeit" },
                    "country": { "id": "1", "code": "de", "name": "Deutschland" } }),
            json!({ "street": "Hauptstr. 3", "zip": "80331", "city": "München",
                    "category": { "id": 49, "name": "Rechnungsadresse" },
                    "country": { "id": "1", "code": "de", "name": "Deutschland" } }),
        ];
        let r = format_recipient(&contact, pick_address(&addresses), "Fallback");
        assert_eq!(r.address, "Muster GmbH\nHauptstr. 3\n80331 München");
        assert!(r.complete);

        let abroad = json!({ "street": "Ring 2", "zip": "1010", "city": "Wien",
                             "country": { "id": "2", "code": "at", "name": "Österreich" } });
        let r = format_recipient(&json!({ "surename": "Eva", "familyname": "Berg" }), Some(&abroad), "X");
        assert_eq!(r.address, "Eva Berg\nRing 2\n1010 Wien\nÖsterreich");

        let r = format_recipient(&contact, pick_address(&[]), "Fallback");
        assert_eq!(r.address, "Muster GmbH");
        assert!(!r.complete);
    }

    #[test]
    fn taktung_rundet_immer_auf() {
        assert_eq!(round_up(1, 15), 15);
        assert_eq!(round_up(15, 15), 15);
        assert_eq!(round_up(16, 15), 30);
        assert_eq!(round_up(90, 30), 90);
        // 0 und 1 bedeuten „minutengenau“ und dürfen nichts verändern.
        assert_eq!(round_up(37, 0), 37);
        assert_eq!(round_up(37, 1), 37);
    }

    #[test]
    fn stunden_werden_auf_zwei_stellen_gerundet() {
        assert_eq!(hours_of(60), 1.0);
        assert_eq!(hours_of(90), 1.5);
        assert_eq!(hours_of(20), 0.33);
        assert_eq!(hours_of(100), 1.67);
    }

    #[test]
    fn betrag_beruecksichtigt_taktung() {
        // 37 min bei 15er-Taktung → 45 min → 0,75 h × 100 € = 75 €,
        // nicht 61,67 € wie bei reiner Minutenrechnung.
        assert_eq!(position_amount(37, 15, 10000), (45, 0.75, 7500));
        // Minutengenau: 20 min → 0,33 h → 33 €, wie SevDesk es rechnet.
        assert_eq!(position_amount(20, 0, 10000), (20, 0.33, 3300));
    }

    /// Der lokal ausgewiesene Betrag muss dem entsprechen, was SevDesk aus
    /// Menge × Preis errechnet — sonst weicht die Rechnung von der Vorschau ab.
    #[test]
    fn betrag_entspricht_menge_mal_preis() {
        for (minutes, rate_cents) in [(100i64, 9500i64), (37, 8000), (455, 12550), (7, 6000)] {
            let hours = hours_of(minutes);
            let ours = (hours * rate_cents as f64).round() as i64;
            let sevdesk = (hours * (rate_cents as f64 / 100.0) * 100.0).round() as i64;
            assert_eq!(ours, sevdesk, "bei {minutes} min zu {rate_cents} ct");
        }
    }
}
