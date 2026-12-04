use std::{fmt::Write, sync::Arc};

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{Days, NaiveDate};
use takumi::{parse_html, prelude::*, render, write_image};

use crate::github::Report;

const WIDTH: u32 = 960;
const HEIGHT: u32 = 592;
const COLORS: [&str; 12] = [
    "#8196f5", "#fa9387", "#c9f07a", "#fadd7c", "#c9bcf5", "#faaccf", "#8be4b6", "#fab775",
    "#7cdbe4", "#e788f5", "#dcb996", "#fa89ba",
];
const STAT_NAMES: [&str; 5] = [
    "Stars earned",
    "Commits · last year",
    "Pull requests",
    "Issues",
    "Repos with commits · last year",
];

pub struct Renderer(Fonts);

impl Renderer {
    pub fn new() -> Result<Self> {
        let mut fonts = Fonts::default();
        fonts.register(FontResource::new(include_bytes!("../assets/Inter.ttf")))?;
        Ok(Self(fonts))
    }

    pub fn png(&self, report: &Report) -> Result<Vec<u8>> {
        let mut stats = String::new();
        for (label, count) in STAT_NAMES.iter().zip(report.stats) {
            write!(
                stats,
                r#"<div class="stat-row"><span class="stat-name">{label}</span><span class="stat-value">{}</span></div>"#,
                grouped(count)
            )?;
        }
        let title = truncate(&report.name, 38);
        let (graph, axes) = weekly_graph(&report.weeks);
        let languages = language_panel(&report.languages)?;
        let variables = [
            ("title", escape(&title)),
            ("handle", format!("@{}", escape(&report.login))),
            ("contributions", grouped(report.contributions)),
            ("public", grouped(report.public)),
            ("private", grouped(report.private)),
            ("joined", report.joined.format("%b %Y").to_string()),
            (
                "graph",
                format!("data:image/svg+xml;base64,{}", STANDARD.encode(graph)),
            ),
            ("axes", axes),
            ("stats", stats),
            (
                "language_scope",
                if report.single_repo {
                    "ONE REPOSITORY".into()
                } else {
                    "PUBLIC + PRIVATE".into()
                },
            ),
            ("languages", languages),
        ];
        let template = include_str!("report.html");
        let mut markup = String::new();
        let mut parts = template.split("{{");
        markup.push_str(parts.next().unwrap_or_default());
        for part in parts {
            if let Some((key, tail)) = part.split_once("}}") {
                let value = variables
                    .iter()
                    .find(|(name, _)| *name == key)
                    .ok_or_else(|| anyhow::anyhow!("unknown report template variable: {key}"))?;
                markup.push_str(&value.1);
                markup.push_str(tail);
            }
        }
        let markup = parse_html(&markup, FromHtmlOptions::default())?;
        let stylesheet = Arc::new(StyleSheet::parse(&markup.css.join("\n"))?);
        let bitmap = render(
            RenderOptions::builder()
                .viewport(Viewport::new((WIDTH, HEIGHT)))
                .node(markup.node)
                .fonts(&self.0)
                .stylesheet(stylesheet)
                .build(),
        )?;
        let mut png = Vec::new();
        write_image(&bitmap, &mut png, OutputFormat::Png)?;
        Ok(png)
    }
}

fn language_panel(languages: &[(String, f64)]) -> Result<String> {
    if languages.is_empty() {
        return Ok(r#"<div class="empty">No language data after filtering.</div>"#.into());
    }
    let mut panel = String::from(r#"<div class="bar">"#);
    for ((_, percent), color) in languages.iter().zip(COLORS) {
        write!(
            panel,
            r#"<div class="segment" style="width:{percent:.4}%;background:{color}"></div>"#
        )?;
    }
    panel.push_str("</div>");
    for (row, items) in languages.chunks(2).enumerate() {
        panel.push_str(r#"<div class="language-row">"#);
        for (column, (name, percent)) in items.iter().enumerate() {
            let name = escape(&truncate(name, 22));
            let color = COLORS[row * 2 + column];
            write!(
                panel,
                r#"<div class="language"><div class="swatch" style="background:{color}"></div><span class="language-name">{name}</span><span class="percent">{percent:.1}%</span></div>"#
            )?;
        }
        if items.len() == 1 {
            panel.push_str(r#"<div class="language" style="border-bottom:0"></div>"#);
        }
        panel.push_str("</div>");
    }
    Ok(panel)
}

fn weekly_graph(weeks: &[(NaiveDate, u64)]) -> (String, String) {
    const LEFT: f64 = 45.0;
    const BASE: f64 = 124.0;
    const PLOT_WIDTH: f64 = 579.0;
    const PLOT_HEIGHT: f64 = 108.0;
    let max = weeks.iter().map(|(_, count)| *count).max().unwrap_or(0);
    let step = (max.div_ceil(3)).max(1);
    let scale = 3 * step;
    let x = |index: usize| {
        LEFT + PLOT_WIDTH * index as f64 / (weeks.len().saturating_sub(1).max(1)) as f64
    };
    let y = |count: u64| BASE - PLOT_HEIGHT * count as f64 / scale as f64;
    let mut svg = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="636" height="148" viewBox="0 0 636 148"><defs><linearGradient id="area" x2="0" y2="1"><stop stop-color="#8196f5" stop-opacity=".62"/><stop offset="1" stop-color="#8196f5" stop-opacity=".16"/></linearGradient></defs>"##,
    );
    let mut labels = String::new();
    for i in 0..=3 {
        let point = y(i * step);
        let top = point - 7.0;
        let _ = write!(
            svg,
            r##"<path d="M45 {point:.2} H624" stroke="#c9c2b7" stroke-dasharray="3 4"/>"##
        );
        let _ = write!(
            labels,
            r#"<div class="axis" style="left:0;top:{top:.2}px;width:37px;text-align:right">{}</div>"#,
            grouped(i * step)
        );
    }
    if !weeks.is_empty() {
        let mut line = format!("M{LEFT} {:.2}", y(weeks[0].1));
        for (i, &(_, amount)) in weeks.iter().enumerate().skip(1) {
            let _ = write!(line, " L{:.2} {:.2}", x(i), y(amount));
        }
        let end = x(weeks.len() - 1);
        let _ = write!(
            svg,
            r##"<path d="{line} L{end:.2} {BASE:.2} H{LEFT} Z" fill="url(#area)"/><path d="{line}" fill="none" stroke="#3554f5" stroke-width="2.5" stroke-linejoin="round"/>"##
        );
        let intervals = weeks.len().saturating_sub(1).min(6);
        for label in 0..=intervals {
            let index = (weeks.len() - 1) * label / intervals.max(1);
            let date = weeks[index].0.format("%b %y");
            let left = if label == 0 {
                x(index)
            } else if label == intervals {
                x(index) - 33.0
            } else {
                x(index) - 16.0
            };
            let _ = write!(
                labels,
                r#"<div class="axis" style="left:{left:.2}px;top:130px">{date}</div>"#
            );
        }
    }
    svg.push_str("</svg>");
    (svg, labels)
}

fn grouped(count: u64) -> String {
    let raw = count.to_string();
    let mut result = String::new();
    for (i, digit) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.into();
    }
    value
        .chars()
        .take(limit - 1)
        .chain(std::iter::once('…'))
        .collect()
}

pub fn demo() -> Report {
    let start = NaiveDate::from_ymd_opt(2025, 12, 7).unwrap();
    let pattern = [
        35, 43, 23, 29, 55, 42, 59, 36, 45, 89, 110, 161, 123, 201, 118, 134, 106, 81, 49, 38, 45,
        92, 55, 104, 80, 78, 33, 41, 70, 86, 72, 99, 104, 68, 29, 52, 61, 49, 22, 34, 35, 16, 20,
        73, 84, 119, 160, 270, 329, 248, 295, 126,
    ];
    let languages = [
        ("Dart", 33.2),
        ("Rust", 21.4),
        ("Go", 13.8),
        ("TypeScript", 8.5),
        ("C#", 6.2),
        ("Python", 4.3),
        ("JavaScript", 2.8),
        ("C++", 2.2),
        ("Kotlin", 1.9),
        ("Swift", 1.7),
        ("Shell", 1.4),
        ("Lua", 1.1),
    ];
    Report {
        login: "octo-example".into(),
        name: "Octo Example".into(),
        joined: "2018-06-01T00:00:00Z".parse().unwrap(),
        contributions: pattern.iter().sum(),
        weeks: pattern
            .into_iter()
            .enumerate()
            .map(|(i, count)| (start + Days::new(i as u64 * 7), count))
            .collect(),
        public: 49,
        private: 28,
        single_repo: false,
        stats: [236, 2148, 121, 46, 37],
        languages: languages
            .into_iter()
            .map(|(name, percent)| (name.into(), percent))
            .collect(),
    }
}
