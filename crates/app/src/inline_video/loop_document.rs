//! A bounded, in-memory projection of the document. The Loop session owns
//! synchronization and editing. No raw page markup enters the chat renderer.
use crate::render::{Block, layout_blocks};
use serde::Deserialize;
use teams_core::Span;

#[derive(Deserialize)]
struct Snapshot {
    title: String,
    blocks: Vec<Section>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Section {
    Embedded {
        embedded: bool,
    },
    Paragraph {
        runs: Vec<Run>,
        heading: u8,
        level: u8,
        number: u32,
        checked: Option<bool>,
    },
    Table {
        rows: Vec<Vec<Vec<Run>>>,
    },
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Run {
    text: String,
    href: String,
    bold: bool,
    italic: bool,
    strike: bool,
}

fn inline(runs: Vec<Run>) -> Vec<Span> {
    runs.into_iter()
        .filter(|run| !run.text.is_empty())
        .map(|run| {
            let mut span = Span::Text(run.text);
            if run.bold {
                span = Span::Bold(vec![span]);
            }
            if run.italic {
                span = Span::Italic(vec![span]);
            }
            if run.strike {
                span = Span::Strike(vec![span]);
            }
            if run.href.starts_with("https://") && !run.href.contains(char::is_whitespace) {
                span = Span::Link {
                    url: run.href,
                    children: vec![span],
                };
            }
            span
        })
        .collect()
}

pub(super) struct Document {
    pub title: String,
    pub blocks: Vec<Block>,
}

#[cfg(test)]
pub(super) fn decode(payload: &str) -> Option<Document> {
    decode_with_link(payload, None)
}

pub(super) fn decode_with_link(payload: &str, link: Option<&str>) -> Option<Document> {
    let snapshot: Snapshot = serde_json::from_str(payload).ok()?;
    if snapshot.blocks.len() > 1500 {
        return None;
    }
    let mut blocks = Vec::new();
    for section in snapshot.blocks {
        let spans = match section {
            Section::Embedded { embedded } => {
                if !embedded {
                    return None;
                }
                vec![Span::Link {
                    url: link?.to_owned(),
                    children: vec![Span::Text(
                        crate::i18n::tr("text_viewer.open_in_browser").to_string(),
                    )],
                }]
            }
            Section::Table { rows } => {
                if rows.len() > 500 || rows.iter().any(|row| row.len() > 50) {
                    return None;
                }
                vec![Span::Table {
                    header_rows: 0,
                    aligns: vec![],
                    rows: rows
                        .into_iter()
                        .map(|row| row.into_iter().map(inline).collect())
                        .collect(),
                }]
            }
            Section::Paragraph {
                runs,
                heading,
                level,
                number,
                checked,
            } => {
                let mut children = inline(runs);
                if let Some(done) = checked {
                    children.insert(0, Span::Text(if done { "☑  " } else { "☐  " }.into()));
                } else if heading > 0 {
                    children = vec![Span::Heading {
                        level: heading.min(3),
                        children,
                    }];
                } else if level > 0 {
                    children = vec![Span::List {
                        ordered: number > 0,
                        start: number.clamp(1, 999999),
                        items: vec![children],
                    }];
                }
                if level > 1 {
                    children = vec![Span::Indent {
                        level: (level - 1).min(8),
                        children,
                    }];
                }
                children
            }
        };
        blocks.extend(layout_blocks(&spans));
    }
    (!blocks.is_empty()).then(|| Document {
        title: snapshot.title.chars().take(256).collect(),
        blocks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_document_structure_without_executing_markup() {
        let doc = decode(
            r#"{"title":"Plan","blocks":[
            {"heading":1,"level":0,"number":0,"runs":[{"text":"Tasks"}]},
            {"heading":0,"level":1,"number":3,"runs":[{"text":"Item"}]},
            {"heading":0,"level":1,"number":0,"checked":true,"runs":[{"text":"Done"}]},
            {"rows":[[[{"text":"One"}],[{"text":"Two"}]]]}
        ]}"#,
        )
        .unwrap();
        assert_eq!(doc.title, "Plan");
        assert!(matches!(
            doc.blocks.as_slice(),
            [
                Block::Heading { level: 1, .. },
                Block::List {
                    ordered: true,
                    start: 3,
                    ..
                },
                Block::Paragraph(_),
                Block::Table { .. }
            ]
        ));
        assert_eq!(
            inline(vec![Run {
                text: "<b>plain</b>".into(),
                href: "javascript:bad()".into(),
                ..Default::default()
            }]),
            vec![Span::Text("<b>plain</b>".into())]
        );
    }

    #[test]
    fn rejects_missing_or_empty_document_and_keeps_https_links() {
        assert!(decode("").is_none());
        assert!(decode(r#"{"title":"","blocks":[]}"#).is_none());
        assert!(matches!(
            inline(vec![Run {
                text: "Read".into(),
                href: "https://example.org".into(),
                ..Default::default()
            }])
            .as_slice(),
            [Span::Link { .. }]
        ));
    }
}
