use super::*;
use crate::graph_events::{attribute, unescape};
use crate::pins::transport::{CSA_RESOURCE, CSA_SCOPE};

pub(crate) fn transcript_link(content: &str) -> Option<String> {
    content.split("<item ").skip(1).find_map(|tag| {
        let tag = tag.split_once('>')?.0;
        let tag = format!(" {tag}");
        if attribute(&tag, "type")? != "amsTranscript" {
            return None;
        }
        let url = unescape(attribute(&tag, "uri")?);
        valid(&url).then_some(url)
    })
}

pub(super) fn valid(url: &str) -> bool {
    crate::is_ams_object_url(url) && url.ends_with("/views/transcript")
}

pub(super) async fn download(session: &Session, url: &str) -> Result<String, TranscriptError> {
    if !valid(url) {
        return Err(TranscriptError::NoTranscript);
    }
    const SCRIPT: &str = concat!(
        include_str!("../../assets/skype_token.js"),
        r#"
        const response = await fetch(args.url, {
            headers: {Authorization: 'skype_token ' + skypeCache.token, 'x-ms-client-version': '1415/1.0.0.2018090100'},
            redirect: 'error'
        });
        return {status: response.status, body: response.ok ? await response.text() : null};
    "#
    );
    let data = session
        .run_with_token(
            session::App::Teams,
            &Scope::new(CSA_RESOURCE, CSA_SCOPE),
            SCRIPT,
            &serde_json::json!({"url":url}),
            false,
        )
        .await
        .map_err(request_failure)?;
    if matches!(data["status"].as_u64(), Some(401 | 403)) {
        return Err(TranscriptError::AccessDenied);
    }
    data["body"]
        .as_str()
        .filter(|s| s.starts_with("WEBVTT"))
        .map(str::to_owned)
        .ok_or(TranscriptError::NoTranscript)
}

fn seconds(stamp: &str) -> Option<f64> {
    let mut parts = stamp.split(':').rev();
    let s = parts.next()?.parse::<f64>().ok()?;
    let m = parts.next()?.parse::<u32>().ok()?;
    let h = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    (parts.next().is_none() && (0.0..60.0).contains(&s) && m < 60)
        .then_some(h as f64 * 3600.0 + m as f64 * 60.0 + s)
}

pub(super) fn turns(vtt: &str) -> Vec<TranscriptTurn> {
    let normalized = vtt.replace("\r\n", "\n");
    let turns = normalized
        .split("\n\n")
        .filter_map(|block| {
            let mut lines = block.lines();
            let (start, end) = lines.find_map(|line| line.split_once(" --> "))?;
            let body = lines.collect::<Vec<_>>().join(" ");
            let body = body.trim();
            let (speaker, text) = body
                .strip_prefix("<v ")
                .and_then(|s| s.split_once('>'))
                .unwrap_or(("", body));
            let text = text.trim_end_matches("</v>").trim();
            if text.is_empty() {
                return None;
            }
            Some(TranscriptTurn {
                speaker: unescape(speaker.trim()),
                text: unescape(text),
                start_seconds: seconds(start.trim())?,
                end_seconds: seconds(end.split_whitespace().next()?)?,
            })
        })
        .collect();
    crate::transcripts::merge_consecutive_turns(turns)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_trusted_transcript_views() {
        assert!(transcript_link(r#"<item type="amsTranscript" uri="https://eu.asyncgw.teams.microsoft.com/v1/objects/id/views/transcript"/>"#).is_some());
        assert!(!valid("https://example.com/v1/objects/id/views/transcript"));
        assert!(!valid(
            "https://eu.asyncgw.teams.microsoft.com/v1/objects/id/views/video"
        ));
    }
    #[test]
    fn speakers_come_from_voice_tags_only() {
        assert!(turns("WEBVTT\n\n").is_empty());
        let t = turns(
            "WEBVTT\r\n\r\nabc\r\n00:00:01.250 --> 00:00:03.500\r\n<v Sam>Hello &amp; welcome</v>\r\n\r\n00:04.000 --> 00:05.000\r\nHi",
        );
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].start_seconds, 1.25);
        assert_eq!(t[0].speaker, "Sam");
        assert_eq!(t[0].text, "Hello & welcome");
        assert!(t[1].speaker.is_empty());
    }
}
