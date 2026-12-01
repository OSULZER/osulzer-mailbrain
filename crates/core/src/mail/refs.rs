//! Message ids in `In-Reply-To` and `References` (RFC 5322 3.6.4): the tokens a reply
//! may carry, the cap on their number, and the `References` value of a reply.

/// At most this many ids in a reply's `References` (and in a stored header).
pub(crate) const MAX_REFERENCES: usize = 20;

/// Longer ids are dropped: a reply copies them into one unfoldable header line, which
/// strict SMTP servers reject beyond 998 octets.
pub(crate) const MAX_ID_LEN: usize = 250;

/// The `<...>` ids of a header value: whitespace-separated words that start with `<`, end
/// with `>`, are 3 to [`MAX_ID_LEN`] bytes long and are ASCII graphic only. Other text is
/// dropped; lettre would RFC 2047-encode a non-ASCII word, which `References` must not contain.
pub(crate) fn id_tokens(raw: &str) -> Vec<&str> {
    raw.split_ascii_whitespace()
        .filter(|w| {
            w.len() > 2
                && w.len() <= MAX_ID_LEN
                && w.starts_with('<')
                && w.ends_with('>')
                && w.bytes().all(|b| b.is_ascii_graphic())
        })
        .collect()
}

/// With more than [`MAX_REFERENCES`] ids, keeps the first and the last
/// `MAX_REFERENCES - 1` (the root of the thread and its newest part).
pub(crate) fn cap_ids(mut ids: Vec<&str>) -> Vec<&str> {
    if ids.len() > MAX_REFERENCES {
        ids.drain(1..ids.len() - (MAX_REFERENCES - 1));
    }
    ids
}

/// The `References` value of a reply to the parent `parent_id`: the parent's `References`
/// ids, or without those its `In-Reply-To` when that holds exactly one id, then the parent
/// id unless it is already the last one; capped by [`cap_ids`], joined by single spaces.
pub(crate) fn references_for_reply(
    parent_references: Option<&str>,
    parent_in_reply_to: Option<&str>,
    parent_id: &str,
) -> String {
    let mut ids = parent_references.map(id_tokens).unwrap_or_default();
    if ids.is_empty() {
        let irt = parent_in_reply_to.map(id_tokens).unwrap_or_default();
        if irt.len() == 1 {
            ids = irt;
        }
    }
    if ids.last() != Some(&parent_id) {
        ids.push(parent_id);
    }
    cap_ids(ids).join(" ")
}

/// The stored form of an `In-Reply-To` or `References` value: its ids, capped, joined by
/// single spaces; `None` when it holds no id.
pub(crate) fn stored_ids(raw: &str) -> Option<String> {
    let ids = cap_ids(id_tokens(raw));
    (!ids.is_empty()).then(|| ids.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_append_the_parent_to_its_references() {
        assert_eq!(
            references_for_reply(Some("<a@x> <b@x>"), Some("<b@x>"), "<c@x>"),
            "<a@x> <b@x> <c@x>"
        );
    }

    #[test]
    fn without_references_a_single_in_reply_to_comes_first() {
        assert_eq!(
            references_for_reply(None, Some("<b@x>"), "<c@x>"),
            "<b@x> <c@x>"
        );
        assert_eq!(
            references_for_reply(None, Some("<a@x> <b@x>"), "<c@x>"),
            "<c@x>"
        );
        assert_eq!(references_for_reply(None, None, "<c@x>"), "<c@x>");
    }

    #[test]
    fn junk_is_dropped_and_the_parent_is_not_repeated() {
        assert_eq!(
            references_for_reply(Some("<a@x>  junk\r\n <c@x>"), None, "<c@x>"),
            "<a@x> <c@x>"
        );
    }

    #[test]
    fn a_long_chain_keeps_the_first_and_the_newest_ids() {
        let chain: Vec<String> = (1..=30).map(|i| format!("<m{i}@x>")).collect();
        let r = references_for_reply(Some(&chain.join(" ")), None, "<p@x>");
        let ids: Vec<&str> = r.split(' ').collect();
        assert_eq!(ids.len(), MAX_REFERENCES);
        assert_eq!(ids[0], "<m1@x>");
        assert_eq!(ids[1], "<m13@x>");
        assert_eq!(*ids.last().unwrap(), "<p@x>");
    }

    #[test]
    fn over_long_ids_are_dropped() {
        let make = |n: usize| format!("<{}@x>", "a".repeat(n - 4));
        let long = make(MAX_ID_LEN + 1);
        let fits = make(MAX_ID_LEN);
        assert_eq!(long.len(), 251);
        assert_eq!(fits.len(), 250);
        assert!(id_tokens(&long).is_empty());
        assert_eq!(id_tokens(&fits), vec![fits.as_str()]);
        assert_eq!(stored_ids(&long), None);
        assert_eq!(
            references_for_reply(Some(&format!("<a@x> {long}")), None, "<p@x>"),
            "<a@x> <p@x>"
        );
    }

    #[test]
    fn non_ascii_ids_are_dropped_and_storage_caps_like_the_reply() {
        assert_eq!(id_tokens("<ü@x> <a@x> <> <b@x"), vec!["<a@x>"]);
        assert_eq!(stored_ids("  junk "), None);
        let chain: Vec<String> = (1..=30).map(|i| format!("<m{i}@x>")).collect();
        let stored = stored_ids(&chain.join(" ")).unwrap();
        assert_eq!(
            references_for_reply(Some(&stored), None, "<p@x>"),
            references_for_reply(Some(&chain.join(" ")), None, "<p@x>")
        );
    }
}
