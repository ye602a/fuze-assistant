//! Bounded event reassembly. Events invalidate context; they never prove authenticated state.
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Invalidation {
    Context,
    ChampSelect,
    Locale,
}

macro_rules! subscription {
    ($kind:ident, $first:literal $(, $part:literal)+) => {
        (
            concat!("/", $first $(, "/", $part)+),
            concat!("[5,\"OnJsonApiEvent_", $first $(, "_", $part)+, "\"]").as_bytes(),
            Invalidation::$kind,
        )
    };
}

pub(crate) const SUBSCRIPTIONS: &[(&str, &[u8], Invalidation)] = &[
    subscription!(Context, "lol-gameflow", "v1", "gameflow-phase"),
    subscription!(Context, "lol-gameflow", "v1", "session"),
    subscription!(ChampSelect, "lol-champ-select", "v1", "session"),
    subscription!(
        ChampSelect,
        "lol-champ-select",
        "v1",
        "pickable-champion-ids"
    ),
    subscription!(Locale, "riotclient", "region-locale"),
];

#[derive(Default)]
pub struct Fragments {
    bytes: Vec<u8>,
}
impl Fragments {
    pub fn push(&mut self, bytes: &[u8], complete: bool) -> Result<bool> {
        self.push_invalidation(bytes, complete)
            .map(|kind| kind.is_some())
    }

    pub(crate) fn push_invalidation(
        &mut self,
        bytes: &[u8],
        complete: bool,
    ) -> Result<Option<Invalidation>> {
        if self.bytes.len() + bytes.len() > 256 * 1024 {
            crate::wipe(&mut self.bytes);
            self.bytes.clear();
            return Err(Error::ResponseLimit);
        }
        self.bytes.extend_from_slice(bytes);
        if !complete {
            return Ok(None);
        }
        let result = relevant(&self.bytes);
        crate::wipe(&mut self.bytes);
        self.bytes.clear();
        result
    }
}
impl Drop for Fragments {
    fn drop(&mut self) {
        crate::wipe(&mut self.bytes);
    }
}
fn relevant(bytes: &[u8]) -> Result<Option<Invalidation>> {
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Error::InvalidPhase)?;
    let Some(v) = v.as_array() else {
        return Err(Error::InvalidPhase);
    };
    if v.len() != 3 || v[0].as_u64() != Some(8) {
        return Ok(None);
    }
    if !v[1]
        .as_str()
        .is_some_and(|s| s == "OnJsonApiEvent" || s.starts_with("OnJsonApiEvent_"))
    {
        return Ok(None);
    }
    let event_type = v[2]["eventType"].as_str();
    if !matches!(event_type, Some("Create" | "Update" | "Delete")) {
        return Ok(None);
    }
    Ok(v[2]["uri"].as_str().and_then(|uri| {
        SUBSCRIPTIONS.iter().find_map(|&(path, _, kind)| {
            let session = path == "/lol-champ-select/v1/session";
            let matched =
                uri == path || (session && uri.starts_with("/lol-champ-select/v1/session/"));
            matched.then_some(if session && event_type == Some("Delete") {
                Invalidation::Context
            } else {
                kind
            })
        })
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragments_are_bounded_and_only_relevant_events_refresh() {
        let bytes = br#"[8,"OnJsonApiEvent",{"uri":"/lol-champ-select/v1/session","eventType":"Update","data":{}}]"#;
        let mut f = Fragments::default();
        assert!(!f.push(&bytes[..20], false).unwrap());
        assert!(f.push(&bytes[20..], true).unwrap());
        assert!(!f
            .push(
                br#"[8,"OnJsonApiEvent",{"uri":"/other","eventType":"Update"}]"#,
                true
            )
            .unwrap());
        assert!(f.push(&vec![0; 256 * 1024 + 1], false).is_err());
    }

    #[test]
    fn champ_select_session_deletion_requires_a_full_refresh() {
        for uri in [
            "/lol-champ-select/v1/session",
            "/lol-champ-select/v1/session/my-team",
        ] {
            for (event_type, invalidation) in [
                ("Delete", Invalidation::Context),
                ("Update", Invalidation::ChampSelect),
            ] {
                let event = serde_json::json!([
                    8, "OnJsonApiEvent_lol-champ-select_v1_session",
                    {"uri": uri, "eventType": event_type}
                ]);
                assert_eq!(
                    relevant(&serde_json::to_vec(&event).unwrap()),
                    Ok(Some(invalidation))
                );
            }
        }
    }

    #[test]
    fn exact_topics_route_all_five_uris_and_only_locale_invalidates_language() {
        let expected = [
            ("lol-gameflow_v1_gameflow-phase", Invalidation::Context),
            ("lol-gameflow_v1_session", Invalidation::Context),
            ("lol-champ-select_v1_session", Invalidation::ChampSelect),
            (
                "lol-champ-select_v1_pickable-champion-ids",
                Invalidation::ChampSelect,
            ),
            ("riotclient_region-locale", Invalidation::Locale),
        ];
        assert_eq!(SUBSCRIPTIONS.len(), expected.len());
        for (&(uri, subscription, _), (suffix, kind)) in SUBSCRIPTIONS.iter().zip(expected) {
            let topic = format!("OnJsonApiEvent_{suffix}");
            assert_eq!(subscription, serde_json::to_vec(&(5, &topic)).unwrap());
            let event = serde_json::json!([8, topic, {"uri": uri, "eventType": "Update"}]);
            assert_eq!(
                relevant(&serde_json::to_vec(&event).unwrap()),
                Ok(Some(kind))
            );
        }
    }
}
