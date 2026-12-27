use crate::db::{Counts, DAY, Range, Snapshot};
use time::OffsetDateTime;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct AppStats {
    pub name: String,
    pub current: Counts,
    pub previous: Counts,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub end: i64,
    pub days: usize,
    pub apps: Vec<AppStats>,
    pub captions: Vec<String>,
    pub users: Vec<i64>,
}

pub fn date(day: i64) -> time::Date {
    OffsetDateTime::from_unix_timestamp(day * 86400).unwrap().date()
}

pub fn build(db: &Snapshot, end: i64, weekly: bool) -> rusqlite::Result<Report> {
    let days = if weekly { 7 } else { 1 };
    let period = if weekly {
        format!("{} – {}", date(end - 7), date(end - 1))
    } else {
        date(end - 1).to_string()
    };
    let title = format!("Plainstats · {period} UTC\nChange vs previous {days}d");
    let mut captions = vec![title.clone()];
    let mut users = vec![0; 14];
    let mut apps = Vec::new();
    for app in db.apps()? {
        let mut range = Range {
            app_ids: vec![app.id],
            is_test: false,
            from: (end - days) * DAY,
            to: end * DAY,
            segment: Default::default(),
        };
        let (now, current) = db.counts(&range)?;
        range.to = range.from;
        range.from -= days * DAY;
        let (old, previous) = db.counts(&range)?;
        let history = if weekly {
            previous
        } else {
            range.from = (end - 14) * DAY;
            db.counts(&range)?.1
        };
        for (day, counts) in history.into_iter().chain(current) {
            users[(day - end + 14) as usize] += counts.users;
        }
        let mut section = format!(
            "\n\n{}\nUsers {} ({:+}) · Sessions {} ({:+})\nNew installs {} ({:+})",
            app.name,
            now.users,
            now.users - old.users,
            now.sessions,
            now.sessions - old.sessions,
            now.installs,
            now.installs - old.installs
        );
        if weekly {
            range.to = end * DAY;
            range.from = (end - 30) * DAY;
            section.push_str(&format!("\nWAU {} · MAU {}", now.users, db.users(&range)?));
        }
        if captions.last().unwrap().encode_utf16().count() + section.encode_utf16().count() > 1024 {
            captions.push(title.clone());
        }
        captions.last_mut().unwrap().push_str(&section);
        apps.push(AppStats {
            name: app.name,
            current: now,
            previous: old,
        });
    }
    Ok(Report {
        end,
        days: days as usize,
        apps,
        captions,
        users,
    })
}
