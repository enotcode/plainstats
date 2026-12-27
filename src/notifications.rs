//! Optional Telegram summaries. Each schedule remembers the last UTC period delivered.
mod chart;
mod report;
mod telegram;

use crate::{App, blocking_result, login::Session, web::respond};
use askama::Template;
use axum::{
    Extension, Form,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use time::{OffsetDateTime, Time, macros::format_description};

tokio::task_local! {pub(crate) static VISIBLE:bool;}
pub fn visible() -> bool {
    VISIBLE.try_with(|v| *v).unwrap_or(false)
}

#[derive(Default, Serialize, Deserialize)]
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

#[derive(Serialize, Deserialize)]
struct Delivery {
    photo: String,
    #[serde(default)]
    report: Option<report::Report>,
    #[serde(default)]
    accent: String,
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

#[derive(Serialize, Deserialize)]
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
async fn lock_across_processes(app: &App) -> Result<std::fs::File, String> {
    let path = app.config.database.clone();
    blocking_result(move || crate::backups::lock_notifications(&path)).await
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

impl Settings {
    fn is_connected(&self) -> bool {
        !self.token.is_empty() && !self.chat.is_empty()
    }

    /// Keeps the schedules, but nothing that was due before goes to the new chat.
    fn connect(&mut self, token: String, chat: i64, now: i64) -> Result<(), String> {
        let chat = chat.to_string();
        let changed = self.token != token || self.chat != chat;
        for schedule in &mut self.schedules {
            schedule.configure(schedule.since.is_some(), schedule.at.clone(), changed, now)?;
        }
        self.token = token;
        self.chat = chat;
        Ok(())
    }
}

#[derive(Clone)]
struct Message {
    text: String,
    is_error: bool,
}

/// A connection that is not saved yet, so the current one works until the new one does.
#[derive(Default)]
struct Draft {
    token: String,
    chat: String,
    /// Shown once, by the page that follows the form.
    message: Option<Message>,
}

impl Draft {
    fn is_empty(&self) -> bool {
        self.token.is_empty() && self.chat.is_empty() && self.message.is_none()
    }
}

/// Sessions can also end without a logout, so the oldest drafts are dropped.
const MAX_DRAFTS: usize = 20;

/// Each session has its own: a bot token that one has entered must not be used by another. The last changed is last.
#[derive(Default)]
pub struct Drafts(Vec<(Session, Draft)>);

impl Drafts {
    fn edit<T>(&mut self, session: Session, change: impl FnOnce(&mut Draft) -> T) -> T {
        let index = self.0.iter().position(|(owner, _)| *owner == session);
        let mut draft = index.map_or_else(Draft::default, |index| self.0.remove(index).1);
        let result = change(&mut draft);
        if !draft.is_empty() {
            self.0.push((session, draft));
        }
        if self.0.len() > MAX_DRAFTS {
            self.0.remove(0);
        }
        result
    }
}

fn edit_draft<T>(app: &App, session: Session, change: impl FnOnce(&mut Draft) -> T) -> T {
    let mut drafts = app
        .notification_drafts
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    drafts.edit(session, change)
}

pub fn forget_draft(app: &App, session: Session) {
    edit_draft(app, session, |draft| *draft = Draft::default());
}

#[derive(Template)]
#[template(path = "notifications.html")]
struct Page {
    settings: Settings,
    /// The dialog that changes the connection is open.
    editing: bool,
    /// Never shown, only whether there is one.
    has_token: bool,
    chat: String,
    message: Option<Message>,
    offsets: Vec<(i64, String)>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Parameters {
    /// Only "connection".
    dialog: String,
}

pub async fn page(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Query(parameters): Query<Parameters>,
) -> Response {
    let settings = load(&app).await;
    respond(settings.map(|settings| {
        let editing = settings.is_connected() && parameters.dialog == "connection";
        edit_draft(&app, session, |draft| {
            let message = draft.message.take();
            if settings.is_connected() && !editing {
                // The dialog was closed.
                *draft = Draft::default();
            }
            Page {
                editing,
                has_token: !draft.token.is_empty() || !settings.token.is_empty(),
                chat: if draft.chat.is_empty() {
                    settings.chat.clone()
                } else {
                    draft.chat.clone()
                },
                message,
                offsets: offsets(),
                settings,
            }
        })
    }))
}

fn offsets() -> Vec<(i64, String)> {
    (-720i64..=840)
        .step_by(15)
        .map(|m| {
            let sign = if m < 0 { "-" } else { "+" };
            (m, format!("UTC{sign}{:02}:{:02}", m.abs() / 60, m.abs() % 60))
        })
        .collect()
}

#[derive(Deserialize, Default)]
#[serde(default)]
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

fn is_valid_token(token: &str) -> bool {
    token.len() <= 200 && token.contains(':') && token.bytes().all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b))
}

fn numeric(chat: &str) -> Result<i64, String> {
    chat.parse().map_err(|_| "Enter a numeric chat ID.".into())
}

/// What the form for the connection does.
async fn change_connection(app: &App, session: Session, s: &mut Settings, f: &Changes) -> Result<String, String> {
    let typed = f.token.trim();
    if !typed.is_empty() && !is_valid_token(typed) {
        return Err("Enter a valid bot token.".into());
    }
    let token = edit_draft(app, session, |draft| {
        draft.chat = f.chat.trim().into();
        if !typed.is_empty() {
            draft.token = typed.into();
        }
        if draft.token.is_empty() {
            s.token.clone()
        } else {
            draft.token.clone()
        }
    });
    if token.is_empty() {
        return Err("Enter a bot token first.".into());
    }
    if f.action == "discover" {
        // Never enable delivery to a chat until the owner confirms it.
        let found = blocking_result(move || telegram::discover(&token)).await?;
        edit_draft(app, session, |draft| draft.chat = found);
        return Ok("This chat sent the latest message. Send a test message to make sure it is yours.".into());
    }
    let chat = numeric(f.chat.trim())?;
    if f.action == "test" {
        blocking_result(move || telegram::test(&token, chat)).await?;
        return Ok("Test message sent. Check that it arrived in the right chat.".into());
    }
    let checked = token.clone();
    blocking_result(move || telegram::check(&checked, chat)).await?;
    s.connect(token, chat, now())?;
    save(app, s).await?;
    Ok("Telegram is connected.".into())
}

async fn change_schedule(app: &App, s: &mut Settings, f: Changes) -> Result<String, String> {
    if !s.is_connected() {
        return Err("Connect Telegram first.".into());
    }
    if !(0..7).contains(&f.weekday) || !(-720..=840).contains(&f.offset) || f.offset % 15 != 0 {
        return Err("Invalid schedule.".into());
    }
    let moved = s.offset != f.offset;
    let now = now();
    s.schedules[0].configure(f.daily.is_some(), f.daily_time, moved, now)?;
    s.schedules[1].configure(f.weekly.is_some(), f.weekly_time, moved || s.weekday != f.weekday, now)?;
    s.offset = f.offset;
    s.weekday = f.weekday;
    save(app, s).await?;
    Ok("Schedule saved.".into())
}

async fn apply(app: &App, session: Session, s: &mut Settings, f: Changes) -> Result<String, String> {
    match f.action.as_str() {
        "discover" | "test" | "connect" => change_connection(app, session, s, &f).await,
        "schedule" => change_schedule(app, s, f).await,
        "test_saved" => {
            let (token, chat) = (s.token.clone(), numeric(&s.chat)?);
            blocking_result(move || telegram::test(&token, chat)).await?;
            Ok("Test message sent.".into())
        }
        "disconnect" => {
            save(app, &Settings::default()).await?;
            forget_draft(app, session);
            Ok("Telegram is disconnected, and its token is removed.".into())
        }
        _ => Err("Unknown action.".into()),
    }
}

/// Always answers with a redirect, so loading the page again does not send the form again.
pub async fn update(
    State(app): State<App>,
    Extension(session): Extension<Session>,
    Form(form): Form<Changes>,
) -> Response {
    let _guard = app.notifications.lock().await;
    let _file_lock = match lock_across_processes(&app).await {
        Ok(lock) => lock,
        Err(error) => return respond::<Page>(Err(error)),
    };
    let mut settings = match load(&app).await {
        Ok(settings) => settings,
        Err(error) => return respond::<Page>(Err(error)),
    };
    let action = form.action.clone();
    let result = apply(&app, session, &mut settings, form).await;
    // Without a connection, the page has the same form without a dialog.
    let stays_open = match action.as_str() {
        "discover" | "test" => true,
        "connect" => result.is_err(),
        _ => false,
    };
    let is_error = result.is_err();
    let (Ok(text) | Err(text)) = result;
    edit_draft(&app, session, |draft| draft.message = Some(Message { text, is_error }));
    Redirect::to(if stays_open {
        "/notifications?dialog=connection"
    } else {
        "/notifications"
    })
    .into_response()
}

async fn tick(
    app: &App,
    minute: i64,
    send: impl Fn(&str, i64, &str, &[u8]) -> Result<(), String> + Copy + Send + 'static,
) -> Result<(), String> {
    let _guard = app.notifications.lock().await;
    let _file_lock = lock_across_processes(app).await?;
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
        let accent = app.read(|db| db.setting("summary_accent")).await?.unwrap_or_default();
        if s.schedules[i].pending != Some(end) || s.schedules[i].delivery.is_none() {
            let report = app.read_slowly(move |db| report::build(db, end, weekly)).await?;
            let chosen = accent.clone();
            let delivery = blocking_result(move || {
                Ok(Delivery {
                    photo: hex::encode(chart::render(&report, &chosen)?),
                    captions: report.captions.clone(),
                    report: Some(report),
                    accent: chosen,
                })
            })
            .await?;
            s.schedules[i].part = 0;
            s.schedules[i].pending = Some(end);
            s.schedules[i].delivery = Some(delivery);
            save(app, &s).await?;
        }
        let delivery = s.schedules[i].delivery.as_mut().unwrap();
        if delivery.accent != accent
            && let Some(report) = &delivery.report
        {
            delivery.photo = hex::encode(chart::render(report, &accent)?);
            delivery.accent = accent;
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
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cli_restore_does_not_let_a_pending_delivery_overwrite_settings() {
        use std::sync::{Barrier, OnceLock};
        static STARTED: OnceLock<Barrier> = OnceLock::new();
        static RELEASE: OnceLock<Barrier> = OnceLock::new();
        let started = STARTED.get_or_init(|| Barrier::new(2));
        let release = RELEASE.get_or_init(|| Barrier::new(2));
        let place = std::env::temp_dir().join(format!("restore-delivery-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&place).unwrap();
        let path = place.join("plainstats.db").to_str().unwrap().to_owned();
        let copy = place.join("source.db").to_str().unwrap().to_owned();
        let app = App::new(crate::Config {
            address: String::new(),
            database: path.clone(),
            user: String::new(),
            password: String::new(),
            rate_limit: 0,
            update_check: false,
            notifications: true,
        })
        .unwrap();
        let restored = Settings {
            token: "old:bot".into(),
            chat: "111".into(),
            ..Default::default()
        };
        save(&app, &restored).await.unwrap();
        crate::db::back_up(&path, &copy).unwrap();
        let mut current = Settings {
            token: "new:bot".into(),
            chat: "222".into(),
            ..Default::default()
        };
        current.schedules[0].since = Some(0);
        save(&app, &current).await.unwrap();
        let sender = app.clone();
        let delivery = tokio::spawn(async move {
            tick(&sender, 100 * 1440 + 540, |_, _, _, _| {
                STARTED.get().unwrap().wait();
                RELEASE.get().unwrap().wait();
                Ok(())
            })
            .await
            .unwrap();
        });
        tokio::task::spawn_blocking(move || started.wait()).await.unwrap();
        let restored_path = path.clone();
        let restoring = tokio::task::spawn_blocking(move || crate::backups::restore_file(&restored_path, &copy));
        tokio::time::sleep(Duration::from_millis(300)).await;
        tokio::task::spawn_blocking(move || release.wait()).await.unwrap();
        delivery.await.unwrap();
        restoring.await.unwrap().unwrap();
        let actual = load(&app).await.unwrap();
        assert_eq!((actual.token.as_str(), actual.chat.as_str()), ("old:bot", "111"));
        drop(app);
        std::fs::remove_dir_all(place).unwrap();
    }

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
    async fn changing_color_recolors_a_pending_report_without_changing_its_contents() {
        let path = std::env::temp_dir().join(format!("delivery-color-{}.db", getrandom::u64().unwrap()));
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
        let mut settings = Settings {
            token: "123:bot".into(),
            chat: "123".into(),
            ..Default::default()
        };
        settings.schedules[0].since = Some(0);
        save(&app, &settings).await.unwrap();
        let minute = 100 * 1440 + 540;
        tick(&app, minute, |_, _, _, image| {
            let image = tiny_skia::Pixmap::decode_png(image).unwrap();
            assert_eq!(image.pixel(0, 0).unwrap().red(), 11);
            Err("Offline".into())
        })
        .await
        .unwrap();
        app.write(|db| db.save_setting("summary_accent", "blue")).await.unwrap();
        tick(&app, minute + 5, |_, _, _, image| {
            let image = tiny_skia::Pixmap::decode_png(image).unwrap();
            let pixel = image.pixel(0, 0).unwrap();
            assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (31, 95, 191));
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(load(&app).await.unwrap().schedules[0].sent, Some(100));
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
    fn only_the_last_drafts_are_kept() {
        let mut drafts = Drafts::default();
        let session = |number| Session([number; 32]);
        for number in 0..30 {
            drafts.edit(session(number), |draft| draft.chat = number.to_string());
            // Still in use.
            drafts.edit(session(0), |draft| draft.token = "1:a".into());
        }
        assert_eq!(drafts.0.len(), MAX_DRAFTS);
        assert_eq!(drafts.edit(session(0), |draft| draft.chat.clone()), "0");
        assert_eq!(drafts.edit(session(29), |draft| draft.chat.clone()), "29");
        assert_eq!(drafts.edit(session(1), |draft| draft.chat.clone()), "");
        drafts.edit(session(0), |draft| *draft = Draft::default());
        assert!(drafts.0.iter().all(|(owner, _)| *owner != session(0)));
    }

    #[test]
    fn a_new_connection_keeps_the_schedules_but_not_what_was_due() {
        let mut settings = Settings::default();
        settings.connect("1:a".into(), -5, 10).unwrap();
        assert!(settings.is_connected() && settings.schedules.iter().all(|schedule| schedule.since.is_none()));
        settings.schedules[0] = Schedule {
            since: Some(20),
            at: "08:30".into(),
            sent: Some(3),
            pending: Some(4),
            error: "Offline".into(),
            ..Default::default()
        };
        settings.connect("1:a".into(), -5, 30).unwrap();
        assert_eq!(
            (settings.schedules[0].since, settings.schedules[0].pending),
            (Some(20), Some(4))
        );
        settings.connect("1:a".into(), -6, 40).unwrap();
        let daily = &settings.schedules[0];
        assert_eq!((daily.since, daily.sent, daily.pending), (Some(40), Some(3), None));
        assert!(daily.at == "08:30" && daily.error.is_empty() && settings.schedules[1].since.is_none());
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
            assert!(chart::render(&r, "green").unwrap().starts_with(b"\x89PNG"));
        }
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
