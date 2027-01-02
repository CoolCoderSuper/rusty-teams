//! Personal Teams Free chat mute / alerts write (#934).
//!
//! Verified live on `https://teams.live.com/v2/` on 2027-01-02:
//! `PUT .../users/ME/conversations/{id}/properties?name=alerts` with `{"alerts":"false"}` to mute
//! and `{"alerts":"true"}` to unmute. Both returned `200`, with no extra `notificationSettings`
//! write.

use serde_json::json;
use session::{Method, Request, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::hosts::conversation_properties_url;
use super::protocol::{PersonalOperation, PersonalProtocol};
use crate::error::Result;
use crate::messages::{MessageTransport, ensure_success};

pub const ALERTS_PROPERTY_NAME: &str = "alerts";

/// Enable (`true`, unmute) or disable (`false`, mute) alerts on one consumer conversation
/// (page-fetch, `X-Skypetoken` stays in the page). Verified live on `teams.live.com/v2/`
/// (2027-01-02).
pub async fn set_alerts(session: &Session, conversation_id: &str, enabled: bool) -> Result<()> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::MuteChat)?;
    let answer = PersonalCookieTransport::new(session)
        .send(set_alerts_request(conversation_id, enabled))
        .await?;
    ensure_success(&answer)
}

pub fn set_alerts_request(conversation_id: &str, enabled: bool) -> Request {
    let value = if enabled { "true" } else { "false" };
    Request::with_body(
        Method::Put,
        set_alerts_url(conversation_id),
        json!({ ALERTS_PROPERTY_NAME: value }),
    )
}

pub fn set_alerts_url(conversation_id: &str) -> String {
    format!(
        "{}?name={ALERTS_PROPERTY_NAME}",
        conversation_properties_url(conversation_id)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alerts_puts_the_flag_as_text_on_the_conversation() {
        let muted = set_alerts_request("19:chat@thread.v2", false);
        assert_eq!(muted.method, Method::Put);
        assert_eq!(
            muted.url,
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/19%3Achat%40thread%2Ev2/properties?name=alerts"
        );
        assert_eq!(muted.body, Some(json!({ "alerts": "false" })));

        let unmuted = set_alerts_request("19:chat@thread.v2", true);
        assert_eq!(unmuted.method, Method::Put);
        assert_eq!(unmuted.url, muted.url);
        assert_eq!(unmuted.body, Some(json!({ "alerts": "true" })));
    }
}
