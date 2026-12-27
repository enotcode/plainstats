use std::{cmp::Reverse, sync::LazyLock};

use fontdue::{Font, FontSettings};
use tiny_skia::{Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use super::report::{Report, date};
use crate::overview::grouped;

type Color = [u8; 3];
const INK: Color = [23, 32, 34];
const MUTED: Color = [83, 104, 101];
const LOWER: Color = [156, 58, 46];
const LINE: Color = [221, 228, 225];
const WHITE: Color = [255, 255, 255];
const WIDTH: u32 = 960;

static FONT: LazyLock<Font> = LazyLock::new(|| {
    Font::from_bytes(
        include_bytes!("../../assets/NotoSans.ttf") as &[u8],
        FontSettings::default(),
    )
    .expect("bundled Noto Sans font")
});

fn paint([r, g, b]: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, 255);
    paint
}

fn rect(image: &mut Pixmap, x: f32, y: f32, width: f32, height: f32, color: Color) {
    if let Some(rect) = Rect::from_xywh(x, y, width, height) {
        image.fill_rect(rect, &paint(color), Transform::identity(), None);
    }
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|ch| FONT.metrics(ch, size).advance_width).sum()
}

fn text(image: &mut Pixmap, text: &str, mut x: f32, baseline: f32, size: f32, color: Color) {
    let width = image.width() as i32;
    let height = image.height() as i32;
    let pixels = image.data_mut();
    for ch in text.chars() {
        let (m, bitmap) = FONT.rasterize(ch, size);
        let left = x.round() as i32 + m.xmin;
        let top = baseline as i32 - m.ymin - m.height as i32;
        for (row, alphas) in bitmap.chunks(m.width.max(1)).enumerate() {
            for (col, &alpha) in alphas.iter().enumerate() {
                let x = left + col as i32;
                let y = top + row as i32;
                if !(0..width).contains(&x) || !(0..height).contains(&y) || alpha == 0 {
                    continue;
                }
                let pixel = ((y * width + x) * 4) as usize;
                let alpha = u16::from(alpha);
                for (channel, ink) in pixels[pixel..pixel + 3].iter_mut().zip(color) {
                    *channel = ((u16::from(*channel) * (255 - alpha) + u16::from(ink) * alpha) / 255) as u8;
                }
            }
        }
        x += m.advance_width;
    }
}

fn right(image: &mut Pixmap, label: &str, x: f32, y: f32, size: f32, color: Color) {
    text(image, label, x - text_width(label, size), y, size, color);
}

fn delta(current: i64, previous: i64, accent: Color) -> (String, Color) {
    match current - previous {
        0 => ("0".into(), MUTED),
        change if change > 0 => (format!("+{}", grouped(change)), accent),
        change => (format!("−{}", grouped(-change)), LOWER),
    }
}

fn trend(image: &mut Pixmap, report: &Report, accent: Color, tint: Color) {
    text(image, "Active users by day", 42., 341., 30., INK);
    rect(image, 674., 322., 20., 20., tint);
    text(image, "Days in this report", 706., 341., 22., MUTED);

    let (left, right_edge, top, bottom) = (116., 884., 386., 574.);
    let step = (right_edge - left) / (report.users.len() - 1) as f32;
    let x = |i| left + i as f32 * step;
    let max = report.users.iter().copied().max().unwrap_or(0) as f64;
    let rough = (max / 4.).max(1.);
    let magnitude = 10f64.powf(rough.log10().floor());
    let tick = [1., 2., 2.5, 5., 10.]
        .into_iter()
        .find(|step| step * magnitude >= rough)
        .unwrap_or(10.)
        * magnitude;
    let ceiling = tick * 4.;
    let y = |count: f64| bottom - (count / ceiling) as f32 * (bottom - top);
    let first_current = report.users.len() - report.days;
    let highlight = x(first_current) - step / 2.;
    rect(
        image,
        highlight,
        top - 10.,
        right_edge + step / 2. - highlight,
        bottom - top + 20.,
        tint,
    );

    for i in 0..=4 {
        let value = tick * f64::from(i);
        let y = y(value);
        rect(image, left, y, right_edge - left, 1., LINE);
        right(image, &grouped(value.round() as i64), left - 15., y + 7., 20., MUTED);
    }

    let mut path = PathBuilder::new();
    path.move_to(x(0), y(report.users[0] as f64));
    for (i, &users) in report.users.iter().enumerate().skip(1) {
        path.line_to(x(i), y(users as f64));
    }
    if let Some(path) = path.finish() {
        image.stroke_path(
            &path,
            &paint(accent),
            &Stroke {
                width: 4.,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
    for (i, &count) in report.users.iter().enumerate() {
        if let Some(dot) = PathBuilder::from_circle(x(i), y(count as f64), if i >= first_current { 5. } else { 3.5 }) {
            image.fill_path(
                &dot,
                &paint(accent),
                tiny_skia::FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        if [0, 3, 6, 9, 13].contains(&i) {
            let day = date(report.end - (report.users.len() - i) as i64);
            let month = day.month().to_string();
            let label = format!("{} {}", day.day(), &month[..3]);
            text(image, &label, x(i) - text_width(&label, 20.) / 2., 618., 20., MUTED);
        }
    }
}

pub fn render(report: &Report, color: &str) -> Result<Vec<u8>, String> {
    let (accent, tint) = crate::appearance::colors(color);
    let mut apps: Vec<_> = report.apps.iter().collect();
    apps.sort_by_key(|app| Reverse(app.current.users));
    let shown = apps.len().min(5);
    let height = 782 + 54 * shown as u32;
    let mut image = Pixmap::new(WIDTH, height).ok_or("Could not allocate chart")?;
    rect(&mut image, 0., 0., WIDTH as f32, height as f32, WHITE);
    rect(&mut image, 0., 0., WIDTH as f32, 8., accent);
    text(&mut image, "Plainstats", 42., 52., 23., accent);
    right(&mut image, "PRODUCTION", 918., 52., 19., MUTED);
    let title = if report.days == 1 {
        "Daily summary"
    } else {
        "Weekly summary"
    };
    text(&mut image, title, 42., 108., 48., INK);
    let end = date(report.end - 1);
    let period = if report.days == 1 {
        format!("{end} UTC")
    } else {
        format!("{} – {end} UTC", date(report.end - report.days as i64))
    };
    right(&mut image, &period, 918., 103., 24., MUTED);
    rect(&mut image, 42., 139., 876., 142., tint);
    let totals = apps.iter().fold([[0i64; 3]; 2], |mut totals, app| {
        for (total, counts) in totals.iter_mut().zip([app.current, app.previous]) {
            total[0] += counts.users;
            total[1] += counts.sessions;
            total[2] += counts.installs;
        }
        totals
    });
    for (i, label) in ["Users", "Sessions", "New installs"].into_iter().enumerate() {
        let x = 63. + i as f32 * 292.;
        let (change, color) = delta(totals[0][i], totals[1][i], accent);
        text(&mut image, label, x, 176., 25., MUTED);
        text(&mut image, &grouped(totals[0][i]), x, 230., 46., INK);
        text(
            &mut image,
            &format!("{change} vs previous {}d", report.days),
            x,
            263.,
            22.,
            color,
        );
    }

    trend(&mut image, report, accent, tint);

    text(
        &mut image,
        if apps.len() > shown {
            "Top 5 apps by users"
        } else {
            "By app"
        },
        42.,
        688.,
        30.,
        INK,
    );
    for (label, x) in [
        ("Users", 490.),
        ("User change", 636.),
        ("Sessions", 782.),
        ("Installs", 918.),
    ] {
        right(&mut image, label, x, 727., 22., MUTED);
    }
    if apps.is_empty() {
        text(&mut image, "No apps registered", 42., 727., 22., MUTED);
    }
    for (i, app) in apps.into_iter().take(shown).enumerate() {
        let y = 769. + i as f32 * 54.;
        rect(&mut image, 42., y - 29., 876., 1., LINE);
        let mut name: String = app.name.chars().filter(|ch| !ch.is_control()).collect();
        if text_width(&name, 25.) > 365. {
            while text_width(&name, 25.) > 338. {
                name.pop();
            }
            name.push('…');
        }
        text(&mut image, &name, 42., y + 4., 25., INK);
        let (change, color) = delta(app.current.users, app.previous.users, accent);
        right(&mut image, &change, 636., y + 4., 24., color);
        for (count, x) in [
            (app.current.users, 490.),
            (app.current.sessions, 782.),
            (app.current.installs, 918.),
        ] {
            right(&mut image, &grouped(count), x, y + 4., 24., INK);
        }
    }
    let note = if report.apps.len() > shown {
        "Totals sum across apps. See the message for all apps."
    } else {
        "Totals and daily users are summed across apps."
    };
    text(&mut image, note, 42., height as f32 - 18., 19., MUTED);
    image.encode_png().map_err(|error| error.to_string())
}
