use crate::error::AppResult;
use crate::models::{CustomerBucket, Dashboard, DayBucket, MonthBucket, OverdueTask};
use crate::state::AppState;
use chrono::{Datelike, Duration, Local, NaiveDate};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use tauri::State;

fn minutes_since(conn: &Connection, from: NaiveDate) -> AppResult<i64> {
    let value: i64 = conn.query_row(
        "SELECT COALESCE(SUM(duration_minutes),0) FROM time_entries
          WHERE end_time IS NOT NULL AND date(start_time,'localtime') >= ?1",
        params![from.to_string()],
        |r| r.get(0),
    )?;
    Ok(value)
}

#[tauri::command]
pub fn get_dashboard(state: State<'_, AppState>) -> AppResult<Dashboard> {
    let conn = state.db.lock()?;
    let today = Local::now().date_naive();
    let week_start = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    let month_start = today.with_day(1).unwrap_or(today);

    let today_minutes = minutes_since(&conn, today)?;
    let week_minutes = minutes_since(&conn, week_start)?;
    let month_minutes = minutes_since(&conn, month_start)?;

    let customers = customer_buckets(&conn, month_start)?;
    // Unabgerechnete Zeit, getrennt nach „Satz hinterlegt“ und „ohne Satz“:
    // eine Summe, die stillschweigend Kunden ohne Stundensatz unterschlägt,
    // wäre schlicht falsch.
    let unbilled_minutes = customers.iter().map(|c| c.unbilled_minutes).sum();
    let unbilled_minutes_without_rate = customers
        .iter()
        .filter(|c| c.month_cents.is_none())
        .map(|c| c.unbilled_minutes)
        .sum();
    let unbilled_cents = crate::commands::invoicing::unbilled_cents_by_customer(&conn)?
        .values()
        .sum();

    let open_tasks: i64 = conn.query_row(
        "SELECT COUNT(*) FROM tasks t JOIN customers c ON c.id = t.customer_id
          WHERE t.status <> 'done' AND t.archived = 0 AND c.archived = 0",
        [],
        |r| r.get(0),
    )?;
    let active_customers: i64 =
        conn.query_row("SELECT COUNT(*) FROM customers WHERE archived = 0", [], |r| {
            r.get(0)
        })?;

    let mut stmt = conn.prepare(
        "SELECT t.id, t.customer_id, c.name, t.title, t.deadline
           FROM tasks t JOIN customers c ON c.id = t.customer_id
          WHERE t.status <> 'done' AND t.archived = 0 AND c.archived = 0
            AND t.deadline IS NOT NULL AND t.deadline < ?1
          ORDER BY t.deadline ASC LIMIT 50",
    )?;
    let overdue_rows = stmt.query_map(params![today.to_string()], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut overdue = Vec::new();
    for row in overdue_rows {
        let (id, customer_id, customer_name, title, deadline) = row?;
        let days = NaiveDate::parse_from_str(&deadline, "%Y-%m-%d")
            .map(|d| (today - d).num_days())
            .unwrap_or(0);
        overdue.push(OverdueTask {
            id,
            customer_id,
            customer_name,
            title,
            deadline,
            days_overdue: days,
        });
    }
    drop(stmt);

    // Letzte 14 Tage lückenlos, damit das Diagramm keine Tage überspringt.
    let from = today - Duration::days(13);
    let mut stmt = conn.prepare(
        "SELECT date(start_time,'localtime') AS d, COALESCE(SUM(duration_minutes),0)
           FROM time_entries
          WHERE end_time IS NOT NULL AND date(start_time,'localtime') >= ?1
          GROUP BY d",
    )?;
    let mut found: HashMap<String, i64> = HashMap::new();
    let bucket_rows = stmt.query_map(params![from.to_string()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in bucket_rows {
        let (d, m) = row?;
        found.insert(d, m);
    }
    drop(stmt);

    let last_14_days = (0..14)
        .map(|offset| {
            let date = (from + Duration::days(offset)).to_string();
            let minutes = found.get(&date).copied().unwrap_or(0);
            DayBucket { date, minutes }
        })
        .collect();

    Ok(Dashboard {
        today_minutes,
        week_minutes,
        month_minutes,
        unbilled_minutes,
        unbilled_cents,
        unbilled_minutes_without_rate,
        open_tasks,
        overdue,
        last_14_days,
        customers,
        active_customers,
        receipts: crate::commands::income::list_receipts(&conn)?,
        expenses: crate::commands::income::list_expenses(&conn)?,
        last_sevdesk_sync: crate::commands::income::last_sync(&conn)?,
    })
}

/// Kunden mit offener Zeit, laufender Schätzung oder Zeit in diesem Monat.
/// Die Schätzung umfasst Aufgaben, die noch nicht abgerechnet oder archiviert
/// sind; gegengerechnet wird nur die Zeit auf genau diesen Aufgaben.
fn customer_buckets(conn: &Connection, month_start: NaiveDate) -> AppResult<Vec<CustomerBucket>> {
    let earned = crate::commands::invoicing::earned_cents_by_customer(conn, month_start)?;
    let mut stmt = conn.prepare(
        "WITH estimated AS (
            SELECT t.id, t.customer_id, t.estimated_minutes AS minutes
              FROM tasks t
             WHERE t.archived = 0 AND t.invoiced = 0 AND t.estimated_minutes > 0
         ), sums AS (
            SELECT c.id, c.name, c.archived, c.hourly_rate_cents,
                   (SELECT COALESCE(SUM(e.duration_minutes),0) FROM time_entries e
                     WHERE e.customer_id = c.id AND e.end_time IS NOT NULL
                       AND e.invoiced = 0) AS unbilled,
                   (SELECT COALESCE(SUM(e.duration_minutes),0) FROM time_entries e
                     WHERE e.customer_id = c.id AND e.end_time IS NOT NULL
                       AND date(e.start_time,'localtime') >= ?1) AS month,
                   (SELECT COALESCE(SUM(minutes),0) FROM estimated
                     WHERE customer_id = c.id) AS estimate,
                   (SELECT COALESCE(SUM(e.duration_minutes),0)
                      FROM time_entries e JOIN estimated t ON t.id = e.task_id
                     WHERE t.customer_id = c.id AND e.end_time IS NOT NULL) AS tracked
              FROM customers c
         )
         SELECT id, name, hourly_rate_cents, unbilled, month, estimate, tracked
           FROM sums
          WHERE unbilled > 0 OR (archived = 0 AND (month > 0 OR estimate > 0))
          ORDER BY month DESC, unbilled DESC, name",
    )?;
    let rows = stmt.query_map(params![month_start.to_string()], |r| {
        let id: i64 = r.get(0)?;
        let rate: Option<i64> = r.get(2)?;
        Ok(CustomerBucket {
            customer_id: id,
            customer_name: r.get(1)?,
            unbilled_minutes: r.get(3)?,
            month_minutes: r.get(4)?,
            month_cents: rate.map(|_| earned.get(&id).copied().unwrap_or(0)),
            estimated_minutes: r.get(5)?,
            tracked_minutes: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Netto-Rechnungssummen der letzten zwölf Monate, lückenlos für einen
/// Kunden. Maßgeblich ist der Stand aus SevDesk; lokale Rechnungen zählen nur,
/// solange der Abgleich sie noch nicht kennt.
fn month_buckets(
    conn: &Connection,
    customer_id: i64,
    today: NaiveDate,
) -> AppResult<Vec<MonthBucket>> {
    let months: Vec<String> = (0..12)
        .rev()
        .map(|back| {
            let index = today.year() * 12 + today.month0() as i32 - back;
            format!("{:04}-{:02}", index.div_euclid(12), index.rem_euclid(12) + 1)
        })
        .collect();
    let mut stmt = conn.prepare(
        "WITH merged AS (
            SELECT substr(s.invoice_date, 1, 7) AS m, s.net_cents AS cents,
                   COALESCE(
                       (SELECT i.customer_id FROM invoices i
                         WHERE i.sevdesk_invoice_id = s.sevdesk_id LIMIT 1),
                       (SELECT c.id FROM customers c
                         WHERE c.sevdesk_contact_id = s.contact_id LIMIT 1)
                   ) AS customer_id
              FROM sevdesk_invoices s
            UNION ALL
            SELECT strftime('%Y-%m', i.created_at, 'localtime'), i.net_total_cents, i.customer_id
              FROM invoices i
             WHERE NOT EXISTS (SELECT 1 FROM sevdesk_invoices s
                                WHERE s.sevdesk_id = i.sevdesk_invoice_id)
         )
         SELECT m, COALESCE(SUM(cents),0), COUNT(*)
           FROM merged
          WHERE m >= ?1 AND customer_id = ?2
          GROUP BY m",
    )?;
    let mut found: HashMap<String, (i64, i64)> = HashMap::new();
    let rows = stmt.query_map(params![months[0], customer_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })?;
    for row in rows {
        let (m, cents, count) = row?;
        found.insert(m, (cents, count));
    }

    Ok(months
        .into_iter()
        .map(|month| {
            let (cents, invoices) = found.get(&month).copied().unwrap_or((0, 0));
            MonthBucket { month, cents, invoices }
        })
        .collect())
}

#[tauri::command]
pub fn get_customer_revenue(
    state: State<'_, AppState>,
    customer_id: i64,
) -> AppResult<Vec<MonthBucket>> {
    let conn = state.db.lock()?;
    month_buckets(&conn, customer_id, Local::now().date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balken_nutzen_laufende_schaetzungen_und_betrag_den_monat() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO customers (id,name,hourly_rate_cents,created_at) VALUES
                (1,'Mit Satz',5000,''),(2,'Ohne Satz',NULL,''),(3,'Ruht',5000,'');
             INSERT INTO tasks (id,customer_id,title,estimated_minutes,invoiced,archived,created_at) VALUES
                (1,1,'laufend',600,0,0,''),(2,1,'abgerechnet',600,1,1,''),(3,1,'ohne Schätzung',NULL,0,0,'');
             INSERT INTO time_entries
                (customer_id,task_id,start_time,end_time,duration_minutes,invoiced,created_at) VALUES
                (1,1,'2026-11-20T10:00:00Z','2026-11-20T11:00:00Z',60,0,''),
                (1,1,'2026-12-10T10:00:00Z','2026-12-10T12:00:00Z',120,0,''),
                (1,2,'2026-12-11T10:00:00Z','2026-12-11T11:00:00Z',60,1,''),
                (1,3,'2026-12-12T10:00:00Z','2026-12-12T10:30:00Z',30,0,''),
                (2,NULL,'2026-12-12T12:00:00Z','2026-12-12T13:00:00Z',60,0,'');",
        )
        .unwrap();
        let got = customer_buckets(&conn, NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()).unwrap();
        assert_eq!(got.len(), 2, "Kunden ohne Zeit und Schätzung fehlen");
        let a = &got[0];
        assert_eq!((a.estimated_minutes, a.tracked_minutes), (600, 180));
        assert_eq!((a.unbilled_minutes, a.month_minutes, a.month_cents), (210, 210, Some(17_500)));
        assert_eq!((got[1].month_minutes, got[1].month_cents), (60, None));
    }
}
