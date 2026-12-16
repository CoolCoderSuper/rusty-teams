//! Read Loop canvas paragraphs from a SharePoint Fluid snapshot. Only replay
//! linear SharedString histories. Concurrent operations require MergeTree's
//! reference-sequence transforms and must be left to the collaborative editor.
use crate::transcripts::share_id;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use session::trusted_url::{HostRule, trusted_https_url};
use session::{Request, Scope, Session};

pub async fn read(session: &Session, link: &str) -> Option<String> {
    let url = trusted_https_url(link, &[HostRule::Domain("sharepoint.com")])?;
    if !url.host_str()?.ends_with(".sharepoint.com") || !url.path().starts_with("/:fl:/") {
        return None;
    }
    let site = url.origin().ascii_serialization();
    let scope = Scope::new(site.clone(), ".default");
    let item = session
        .send(
            Request::get(format!(
                "{site}/_api/v2.1/shares/{}/driveItem?$select=id,parentReference,name",
                share_id(link)
            )),
            &scope,
        )
        .await
        .ok()?
        .body;
    let title = item["name"].as_str()?;
    let title = title
        .strip_suffix(".loop")
        .or_else(|| title.strip_suffix(".fluid"))?;
    let drive = item["parentReference"]["driveId"].as_str()?;
    let id = item["id"].as_str()?;
    if [drive, id].iter().any(|s| {
        s.is_empty()
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!-_".contains(&b))
    }) {
        return None;
    }
    let mut request = Request::get(format!(
        "{site}/_api/v2.1/drives/{drive}/items/{id}/opStream/snapshots/trees/latest?blobs=2&deltas=1&channels=1"
    ));
    request
        .headers
        .push(("Accept".into(), "application/json".into()));
    let snapshot = session.send(request, &scope).await.ok()?.body;
    project(&snapshot, title)
}

fn blob(snapshot: &Value, entry: &Value) -> Option<Value> {
    let id = entry["id"].as_str()?;
    let data = snapshot["blobs"]
        .as_array()?
        .iter()
        .find(|b| b["id"] == id)?;
    let raw = data["content"].as_str()?;
    if raw.len() > 4_000_000 {
        return None;
    }
    match data["encoding"].as_str()? {
        "base64" => serde_json::from_slice(&STANDARD.decode(raw).ok()?).ok(),
        "utf-8" => serde_json::from_str(raw).ok(),
        _ => None,
    }
}

fn canvas<'a>(snapshot: &Value, entries: &'a [Value]) -> Option<&'a str> {
    let mut found = None;
    for entry in entries {
        let Some(id) = entry["path"]
            .as_str()?
            .strip_prefix(".app/.channels/")
            .and_then(|s| s.strip_suffix("/.component"))
        else {
            continue;
        };
        let info = blob(snapshot, entry)?;
        let pkg: Vec<String> = serde_json::from_str(info["pkg"].as_str()?).ok()?;
        if pkg
            .last()
            .is_some_and(|name| name == "LoopCanvasComponentSingleton")
        {
            if found.is_some() {
                return None;
            }
            found = Some(id);
        }
    }
    found
}

#[derive(Clone, Default)]
struct Format {
    href: String,
    bold: bool,
    italic: bool,
    strike: bool,
    style: String,
    list: String,
}
impl Format {
    fn update(&mut self, props: &Value) {
        for (name, field) in [
            ("style!reference", &mut self.style),
            ("list!reference", &mut self.list),
            ("hyperlink!url", &mut self.href),
        ] {
            if let Some(v) = props.get(name) {
                *field = v.as_str().unwrap_or_default().to_string();
            }
        }
        for (name, field) in [
            ("format!bold", &mut self.bold),
            ("format!italic", &mut self.italic),
            ("format!strikethrough", &mut self.strike),
        ] {
            if let Some(v) = props.get(name) {
                *field = v == true || v == "true";
            }
        }
    }
}

// Fluid positions count UTF-16 code units. Markers occupy one unit and
// terminate paragraphs. Keep runs intact unless an operation splits one.
enum Content {
    Text(Vec<u16>),
    Paragraph,
    Embedded,
}
struct Piece {
    content: Content,
    format: Format,
}
impl Piece {
    fn parse(seg: &Value) -> Option<Self> {
        let mut format = Format::default();
        format.update(&seg["props"]);
        let content = if let Some(text) = seg.as_str().or_else(|| seg["text"].as_str()) {
            Content::Text(text.encode_utf16().collect())
        } else {
            match seg["props"]["nodeType"].as_str()? {
                "Paragraph" => Content::Paragraph,
                "FluidComponent" => Content::Embedded,
                _ => return None,
            }
        };
        Some(Self { content, format })
    }
    fn len(&self) -> usize {
        match &self.content {
            Content::Text(t) => t.len(),
            _ => 1,
        }
    }
}

#[derive(Default)]
struct Canvas(Vec<Piece>);
impl Canvas {
    fn boundary(&mut self, mut offset: usize) -> Option<usize> {
        for i in 0..self.0.len() {
            if offset == 0 {
                return Some(i);
            }
            let piece = &mut self.0[i];
            if offset < piece.len() {
                let Content::Text(t) = &mut piece.content else {
                    return None;
                };
                let right = Piece {
                    content: Content::Text(t.split_off(offset)),
                    format: piece.format.clone(),
                };
                self.0.insert(i + 1, right);
                return Some(i + 1);
            }
            offset -= piece.len();
        }
        (offset == 0).then_some(self.0.len())
    }

    fn apply(&mut self, op: &Value) -> Option<()> {
        if self.0.len() > 8192 {
            return None;
        }
        let pos = op["pos1"].as_u64()? as usize;
        let start = self.boundary(pos)?;
        match op["type"].as_u64()? {
            0 => self.0.insert(start, Piece::parse(&op["seg"])?),
            kind @ (1 | 2) => {
                let to = op["pos2"].as_u64()? as usize;
                if to < pos {
                    return None;
                }
                let end = self.boundary(to)?;
                if kind == 1 {
                    self.0.drain(start..end);
                } else {
                    for piece in &mut self.0[start..end] {
                        piece.format.update(op.get("props")?);
                    }
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn message(&mut self, msg: &Value, store: &str) -> Option<()> {
        match msg["type"].as_str()? {
            "component" => {
                let data = &msg["contents"];
                if data["address"].as_str()? != store {
                    return Some(());
                }
                let channel = &data["contents"]["content"];
                if channel["address"] == "text" {
                    self.apply(&channel["contents"])?;
                }
            }
            "schema" | "idAllocation" | "attach" | "alias" | "blobAttach" => {}
            _ => return None,
        }
        Some(())
    }

    fn blocks(self) -> Option<Vec<Value>> {
        let mut blocks = vec![];
        let mut runs = vec![];
        for piece in self.0 {
            let f = piece.format;
            match piece.content {
                Content::Text(t) => runs.push(json!({
                    "text": String::from_utf16(&t).ok()?,
                    "bold": f.bold, "italic": f.italic, "strike": f.strike, "href": f.href
                })),
                Content::Embedded => blocks.push(json!({"embedded":true})),
                Content::Paragraph => {
                    let heading = f
                        .style
                        .strip_prefix("Heading ")
                        .and_then(|n| n.parse::<u8>().ok())
                        .unwrap_or_default();
                    let mut list = f.list.split(';');
                    let level = list
                        .next()?
                        .parse::<u8>()
                        .ok()
                        .map(|n| n.saturating_add(1))
                        .unwrap_or_default();
                    let checked = match list.nth(1) {
                        Some("0") => Some(false),
                        Some("1") => Some(true),
                        _ => None,
                    };
                    blocks.push(json!({"heading":heading,"level":level,"number":0,"checked":checked,"runs":runs}));
                    runs.clear();
                }
            }
        }
        (runs.is_empty() && !blocks.is_empty() && blocks.len() <= 1500).then_some(blocks)
    }
}

fn project(snapshot: &Value, title: &str) -> Option<String> {
    let tree = &snapshot["trees"][0];
    let entries = tree["entries"].as_array()?;
    let store = canvas(snapshot, entries)?;
    let path = format!(".app/.channels/{store}/.channels/text/content/header");
    let header = blob(snapshot, entries.iter().find(|a| a["path"] == path)?)?;
    let segments = header["segmentTexts"].as_array()?;
    if segments.len() != header["totalSegmentCount"].as_u64()? as usize {
        return None;
    }
    let mut doc = Canvas(segments.iter().map(Piece::parse).collect::<Option<_>>()?);
    if doc.0.iter().map(Piece::len).sum::<usize>() != header["totalLengthChars"].as_u64()? as usize
    {
        return None;
    }
    if snapshot["ops"].as_array()?.len() > 4096 || doc.0.len() > 8192 {
        return None;
    }
    let mut seq = tree["sequenceNumber"].as_u64()?;
    let mut last_change = seq;
    let mut last_client = None;
    for envelope in snapshot["ops"].as_array()? {
        seq = seq.checked_add(1)?;
        if envelope["sequenceNumber"] != seq {
            return None;
        }
        let op = &envelope["op"];
        match op["type"].as_str()? {
            "propose" | "accept" | "reject" | "join" | "leave" | "noClient" | "noop"
            | "summarize" | "summaryAck" | "summaryNack" => {
                continue;
            }
            "op" => {}
            _ => return None,
        }
        let client = op["clientId"].as_str()?;
        if op["referenceSequenceNumber"].as_u64()? < last_change && last_client != Some(client) {
            return None;
        }
        last_change = seq;
        last_client = Some(client);
        let msg: Value = serde_json::from_str(op["contents"].as_str()?).ok()?;
        if msg["type"] == "groupedBatch" {
            for entry in msg["contents"].as_array()? {
                doc.message(&entry["contents"], store)?;
            }
        } else {
            doc.message(&msg, store)?;
        }
    }
    if snapshot["latestSequenceNumber"] != seq {
        return None;
    }
    Some(json!({"title":title,"blocks":doc.blocks()?}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        let package = json!({"pkg":"[\"Root\",\"LoopCanvasComponentSingleton\"]"});
        let header = json!({
            "totalLengthChars": 5,
            "totalSegmentCount": 2,
            "segmentTexts":["A🌎B",{"marker":{"refType":1},"props":{"nodeType":"Paragraph"}}]
        });
        json!({
            "trees":[{"sequenceNumber":0,"entries":[
                {"path":".app/.channels/example/.component","id":"pkg"},
                {"path":".app/.channels/example/.channels/text/content/header","id":"text"}
            ]}],
            "blobs":[{"id":"pkg","encoding":"base64","content":STANDARD.encode(package.to_string())},
                     {"id":"text","encoding":"base64","content":STANDARD.encode(header.to_string())}],
            "ops":[],"latestSequenceNumber":0
        })
    }

    fn operation(seq: u64, client: &str, changes: Vec<Value>) -> Value {
        let changes: Vec<_> = changes
            .into_iter()
            .map(|change| {
                json!({"contents":{
                    "type":"component","contents":{"address":"example","contents":{"type":"op",
                    "content":{"address":"text","contents":change}}}
                }})
            })
            .collect();
        json!({"sequenceNumber":seq,"op":{
            "type":"op","referenceSequenceNumber":0,"clientId":client,
            "contents":json!({"type":"groupedBatch","contents":changes}).to_string()
        }})
    }

    #[test]
    fn replay_uses_utf16_and_applies_formatting_to_the_right_range() {
        let mut s = sample();
        s["ops"] = json!([operation(
            1,
            "a",
            vec![
                json!({"type":1,"pos1":3,"pos2":4}),
                json!({"type":0,"pos1":3,"seg":{"text":"!"}}),
                json!({"type":2,"pos1":3,"pos2":4,"props":{"format!bold":true}}),
                json!({"type":2,"pos1":4,"pos2":5,"props":{"style!reference":"Heading 1"}})
            ]
        )]);
        s["latestSequenceNumber"] = json!(1);
        let data: Value = serde_json::from_str(&project(&s, "Demo").unwrap()).unwrap();
        let block = &data["blocks"][0];
        assert_eq!(block["heading"], 1);
        assert_eq!(block["runs"][0]["text"], "A🌎");
        assert_eq!(block["runs"][1]["text"], "!");
        assert_eq!(block["runs"][1]["bold"], true);
    }

    #[test]
    fn incomplete_and_concurrent_histories_are_rejected() {
        let mut s = sample();
        s["latestSequenceNumber"] = json!(2);
        assert!(project(&s, "Demo").is_none());
        s["ops"] = json!([operation(2, "a", vec![])]);
        assert!(project(&s, "Demo").is_none());
        s["ops"] = json!([operation(1, "a", vec![]), operation(2, "b", vec![])]);
        assert!(project(&s, "Demo").is_none());
    }

    #[test]
    fn malformed_ranges_and_unsupported_operations_fail_closed() {
        for op in [
            json!({"type":1,"pos1":1,"pos2":6}),
            json!({"type":0,"pos1":2,"seg":"split"}),
            json!({"type":4,"pos1":0}),
        ] {
            let mut s = sample();
            s["latestSequenceNumber"] = json!(1);
            s["ops"] = json!([operation(1, "a", vec![op])]);
            assert!(project(&s, "Demo").is_none());
        }
    }
}
