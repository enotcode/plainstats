//! Optional Telegram summaries. Each schedule remembers the last UTC period delivered.
mod chart;
mod report;
mod telegram;

use crate::{App, blocking_result, web::respond};
use askama::Template;
use axum::{Form, extract::State, response::Response};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use time::{OffsetDateTime, Time, macros::format_description};

tokio::task_local! {pub(crate) static VISIBLE:bool;}
pub fn visible() -> bool {
    VISIBLE.try_with(|v| *v).unwrap_or(false)
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Schedule {
    since: Option<i64>,
    at: String,
    sent: Option<i64>,
    part: usize,
    pending: Option<i64>,
    error: String,
    retry: i64,
    #[serde(default)]
    delivery: Option<Delivery>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Delivery {
    photo: String,
    captions: Vec<String>,
}

fn minutes(at: &str) -> Result<i64, String> {
    let time = Time::parse(at, format_description!("[hour]:[minute]")).map_err(|_| "Choose a time.")?;
    Ok(i64::from(time.hour()) * 60 + i64::from(time.minute()))
}

impl Schedule {
    fn configure(&mut self, enabled: bool, at: String, changed: bool, now: i64) -> Result<(), String> {
        minutes(&at)?;
        if changed || self.at != at || enabled != self.since.is_some() {
            *self = Self {
                since: enabled.then_some(now),
                at,
                sent: self.sent,
                ..Default::default()
            };
        }
        Ok(())
    }

    // Unix minutes. Anchor the report to the scheduled instant even after downtime.
    fn due(&self, now: i64, offset: i64, weekday: Option<i64>) -> Option<i64> {
        let since = self.since?;
        let minute = minutes(&self.at).ok()?;
        let mut day = (now + offset - minute).div_euclid(1440);
        if let Some(weekday) = weekday {
            // 1970-01-01 was Thursday, Monday is 0.
            day -= (day + 3 - weekday).rem_euclid(7);
        }
        let scheduled = day * 1440 + minute - offset;
        let end = scheduled.div_euclid(1440);
        (scheduled >= since && self.sent.is_none_or(|last| last < end) && now >= self.retry).then_some(end)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    token: String,
    chat: String,
    offset: i64,
    weekday: i64,
    schedules: [Schedule; 2],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            token: String::new(),
            chat: String::new(),
            offset: 0,
            weekday: 0,
            schedules: std::array::from_fn(|_| Schedule {
                at: "09:00".into(),
                ..Default::default()
            }),
        }
    }
}
async fn load(app: &App) -> Result<Settings, String> {
    app.read(|db| db.setting("telegram"))
        .await?
        .map(|value| serde_json::from_str(&value).map_err(|_| "Invalid notification settings".to_string()))
        .unwrap_or_else(|| Ok(Settings::default()))
}
async fn save(app: &App, settings: &Settings) -> Result<(), String> {
    let value = serde_json::to_string(settings).map_err(|_| "Cannot save notification settings")?;
    app.write(move |db| db.save_setting("telegram", &value)).await
}

#[derive(Template)]
#[template(path = "notifications.html")]
struct Page {
    settings: Settings,
    message: String,
    offsets: Vec<(i64, String)>,
}
fn view(settings: Settings, message: String) -> Page {
    let offsets = (-720i64..=840)
        .step_by(15)
        .map(|m| {
            (
                m,
                format!(
                    "UTC{}{:02}:{:02}",
                    if m < 0 { "-" } else { "+" },
                    m.abs() / 60,
                    m.abs() % 60
                ),
            )
        })
        .collect();
    Page {
        settings,
        message,
        offsets,
    }
}
pub async fn page(State(app): State<App>) -> Response {
    respond(load(&app).await.map(|s| view(s, String::new())))
}

#[derive(Deserialize)]
pub struct Changes {
    action: String,
    token: String,
    chat: String,
    daily: Option<String>,
    weekly: Option<String>,
    daily_time: String,
    weekly_time: String,
    weekday: i64,
    offset: i64,
}
fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp() / 60
}

async fn apply(app: &App, s: &mut Settings, f: Changes) -> Result<String, String> {
    if f.action == "disconnect" {
        *s = Settings::default();
        save(app, s).await?;
        return Ok("Disconnected.".into());
    }
    let token = f.token.trim();
    if !token.is_empty() && token != s.token {
        if token.len() > 200
            || !token.contains(':')
            || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b))
        {
            return Err("Enter a valid bot token.".into());
        }
        *s = Settings {
            token: token.into(),
            ..Default::default()
        };
        if matches!(f.action.as_str(), "discover" | "test") {
            save(app, s).await?;
        }
    }
    if s.token.is_empty() {
        return Err("Enter a bot token first.".into());
    }
    let token = s.token.clone();
    let chat = f.chat.trim();
    match f.action.as_str() {
        "discover" => {
            // Never enable delivery to a chat until the owner confirms it.
            s.chat = blocking_result(move || telegram::discover(&token)).await?;
            Ok("Suggested chat from the latest message. Verify the ID before saving.".into())
        }
        "test" => {
            let id: i64 = chat.parse().map_err(|_| "Enter a numeric chat ID.")?;
            s.chat = id.to_string();
            blocking_result(move || telegram::test(&token, id)).await?;
            Ok("Test message sent. Save to keep your changes.".into())
        }
        "save" => {
            if chat.parse::<i64>().is_err() {
                return Err("Enter a numeric chat ID.".into());
            }
            if !(0..7).contains(&f.weekday) || !(-720..=840).contains(&f.offset) || f.offset % 15 != 0 {
                return Err("Invalid schedule.".into());
            }
            let changed = s.offset != f.offset || s.chat != chat;
            let now = now();
            s.schedules[0].configure(f.daily.is_some(), f.daily_time, changed, now)?;
            s.schedules[1].configure(
                f.weekly.is_some(),
                f.weekly_time,
                changed || s.weekday != f.weekday,
                now,
            )?;
            s.chat = chat.into();
            s.offset = f.offset;
            s.weekday = f.weekday;
            save(app, s).await?;
            Ok("Settings saved.".into())
        }
        _ => Err("Unknown action.".into()),
    }
}

pub async fn update(State(app): State<App>, Form(form): Form<Changes>) -> Response {
    let _guard = app.notifications.lock().await;
    let result = async {
        let mut s = load(&app).await?;
        let testing = form.action == "test";
        match apply(&app, &mut s, form).await {
            Ok(message) => Ok(view(s, message)),
            Err(error) => {
                let mut saved = load(&app).await?;
                if testing {
                    saved.chat = s.chat;
                }
                Ok(view(saved, error))
            }
        }
    }
    .await;
    respond(result)
}

async fn tick(
    app: &App,
    minute: i64,
    send: impl Fn(&str, i64, &str, &[u8]) -> Result<(), String> + Copy + Send + 'static,
) -> Result<(), String> {
    let _guard = app.notifications.lock().await;
    let mut s = load(app).await?;
    if s.token.is_empty() {
        return Ok(());
    }
    if s.schedules.iter().all(|schedule| schedule.since.is_none()) {
        return Ok(());
    }
    let chat = s.chat.parse().map_err(|_| "Invalid saved chat ID")?;
    for i in 0..2 {
        let weekly = i == 1;
        let Some(end) = s.schedules[i].due(minute, s.offset, weekly.then_some(s.weekday)) else {
            continue;
        };
        if s.schedules[i].pending != Some(end) || s.schedules[i].delivery.is_none() {
            let report = app.read_slowly(move |db| report::build(db, end, weekly)).await?;
            let delivery = blocking_result(move || {
                Ok(Delivery {
                    photo: hex::encode(chart::render(&report)?),
                    captions: report.captions,
                })
            })
            .await?;
            s.schedules[i].part = 0;
            s.schedules[i].pending = Some(end);
            s.schedules[i].delivery = Some(delivery);
            save(app, &s).await?;
        }
        let delivery = s.schedules[i].delivery.as_ref().unwrap();
        let photo = hex::decode(&delivery.photo).map_err(|_| "Invalid saved notification image")?;
        let captions = delivery.captions.clone();
        let total = captions.len();
        for (index, caption) in captions.into_iter().enumerate().skip(s.schedules[i].part) {
            let token = s.token.clone();
            let image = photo.clone();
            let result = blocking_result(move || send(&token, chat, &caption, &image)).await;
            let schedule = &mut s.schedules[i];
            if let Err(error) = result {
                schedule.error = error;
                schedule.retry = minute + 5;
                save(app, &s).await?;
                break;
            }
            schedule.error.clear();
            schedule.part = index + 1;
            if index + 1 == total {
                schedule.sent = Some(end);
                schedule.pending = None;
                schedule.delivery = None;
            }
            save(app, &s).await?;
        }
    }
    Ok(())
}

pub async fn keep_schedule(app: App) {
    loop {
        if let Err(error) = tick(&app, now(), telegram::send).await {
            eprintln!("Notification schedule failed: {error}");
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn retry_keeps_the_original_report_after_apps_change() {
        use crate::db::AppDetails;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("delivery-parts-{}.db", getrandom::u64().unwrap()));
        let app = App::new(crate::Config {
            address: String::new(),
            database: path.to_string_lossy().into(),
            user: String::new(),
            password: String::new(),
            rate_limit: 0,
            update_check: false,
            notifications: true,
        })
        .unwrap();
        app.write(|db| {
            for i in 0..20 {
                db.add_app(
                    &format!("app{i}"),
                    &AppDetails {
                        name: format!("Application {i:02}"),
                        namespace: "example".into(),
                        store_url: String::new(),
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let mut settings = Settings {
            token: "123:bot".into(),
            chat: "123".into(),
            ..Default::default()
        };
        settings.schedules[0].since = Some(0);
        save(&app, &settings).await.unwrap();
        let minute = 100 * 1440 + 540;
        CALLS.store(0, Ordering::SeqCst);
        tick(&app, minute, |_, _, _, _| {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(())
            } else {
                Err("Offline".into())
            }
        })
        .await
        .unwrap();
        let saved = load(&app).await.unwrap();
        assert_eq!(saved.schedules[0].part, 1);
        app.write(|db| {
            for i in 0..20 {
                db.delete_app(&format!("app{i}"), &format!("Application {i:02}"))?;
            }
            Ok(())
        })
        .await
        .unwrap();
        CALLS.store(0, Ordering::SeqCst);
        tick(&app, minute + 5, |_, _, caption, _| {
            assert!(caption.contains("Application"));
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        assert!(CALLS.load(Ordering::SeqCst) > 0);
        let saved = load(&app).await.unwrap();
        assert_eq!(saved.schedules[0].sent, Some(100));
        assert!(saved.schedules[0].delivery.is_none());
        drop(app);
        std::fs::remove_file(path).unwrap();
    }
    #[tokio::test]
    async fn failed_delivery_is_retried_and_success_survives_restart() {
        let path = std::env::temp_dir().join(format!("delivery-{}.db", getrandom::u64().unwrap()));
        let open = || {
            App::new(crate::Config {
                address: String::new(),
                database: path.to_string_lossy().into(),
                user: String::new(),
                password: String::new(),
                rate_limit: 0,
                update_check: false,
                notifications: true,
            })
            .unwrap()
        };
        let app = open();
        let mut settings = Settings {
            token: "123:bot".into(),
            chat: "-123".into(),
            ..Default::default()
        };
        settings.schedules[0].since = Some(0);
        save(&app, &settings).await.unwrap();
        let minute = 100 * 1440 + 540;
        tick(&app, minute, |_, _, _, _| Err("Offline".into())).await.unwrap();
        assert_eq!(load(&app).await.unwrap().schedules[0].error, "Offline");
        tick(&app, minute + 4, |_, _, _, _| panic!("early retry"))
            .await
            .unwrap();
        tick(&app, minute + 5, |_, chat, _, image| {
            assert_eq!(chat, -123);
            assert!(image.starts_with(b"\x89PNG"));
            Ok(())
        })
        .await
        .unwrap();
        drop(app);
        let app = open();
        let saved = load(&app).await.unwrap();
        assert_eq!(saved.schedules[0].sent, Some(100));
        assert!(saved.schedules[0].error.is_empty());
        tick(&app, minute + 6, |_, _, _, _| panic!("duplicate")).await.unwrap();
        drop(app);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn only_the_last_missed_period_is_due() {
        let mut schedule = Schedule::default();
        schedule.configure(true, "09:00".into(), false, 1).unwrap();
        assert_eq!(schedule.due(119, 420, None), None);
        assert_eq!(schedule.due(120, 420, None), Some(0));
        assert_eq!(schedule.due(15 * 1440, 420, None), Some(14));
        assert_eq!(schedule.due(15 * 1440, 420, Some(0)), Some(11));
        schedule.sent = Some(14);
        let persisted = serde_json::to_string(&schedule).unwrap();
        let mut restarted: Schedule = serde_json::from_str(&persisted).unwrap();
        assert_eq!(restarted.due(15 * 1440, 420, None), None);
        restarted.retry = 15 * 1440 + 125;
        assert_eq!(restarted.due(15 * 1440 + 120, 420, None), None);
        assert_eq!(restarted.due(15 * 1440 + 125, 420, None), Some(15));
    }

    #[test]
    fn reports_count_only_complete_production_days() {
        use crate::{
            db::{self, AppDetails, DAY, Database},
            event::Event,
        };
        let path = std::env::temp_dir().join(format!("report-{}.db", getrandom::u64().unwrap()));
        let file = path.to_str().unwrap();
        let mut db = Database::open(file).unwrap();
        for id in ["Active", "Idle"] {
            db.add_app(
                id,
                &AppDetails {
                    name: id.into(),
                    namespace: "example".into(),
                    store_url: String::new(),
                },
            )
            .unwrap();
        }
        let events = [(1, false), (29, false), (29, true), (30, false)]
            .into_iter()
            .enumerate()
            .map(|(i, (day, is_test))| Event {
                app_id: "Active".into(),
                user: i.to_string(),
                session: Some(i.to_string()),
                name: Some("TelemetryDeck.Acquisition.newInstallDetected".into()),
                received_at: day * DAY,
                is_test,
                value: None,
                parameters: "{}".into(),
                fingerprint: [i as u8; 32],
            })
            .collect::<Vec<_>>();
        db.insert(&events).unwrap();
        for weekly in [true, false] {
            let r = db::read(file, |snapshot| report::build(snapshot, 30, weekly)).unwrap();
            let text = &r.captions[0];
            assert!(
                text.contains("Active\nUsers 1 (+1) · Sessions 1 (+1)\nNew installs 1 (+1)"),
                "{text}"
            );
            assert!(text.contains("Idle\nUsers 0 (+0)"));
            assert_eq!(text.contains("WAU 1 · MAU 2"), weekly);
            assert_eq!(r.users.iter().sum::<i64>(), 1);
            assert!(chart::render(&r).unwrap().starts_with(b"\x89PNG"));
        }
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
