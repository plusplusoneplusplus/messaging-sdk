//! Slack's message text: escaping, tokens, and rich text blocks for sending.

use crate::wire::{Block, Element, Section};
use messaging_core::{Draft, Mention, Span};
use std::collections::HashMap;

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// A draft as notification text and as the blocks people see. Text elements
/// are literal, so nothing in the draft turns into formatting or a mention.
pub(crate) fn compose(draft: &Draft) -> (String, Vec<Block>) {
    let mut fallback = String::new();
    let mut elements = vec![];
    for span in draft.spans() {
        match span {
            Span::Text(text) => {
                fallback.push_str(&escape(text));
                elements.push(Element::Text { text: text.to_owned() });
            }
            Span::Mention(mention) => {
                fallback.push_str(&format!("<@{}>", mention.user));
                elements.push(Element::User { user_id: mention.user.to_string() });
            }
        }
    }
    if elements.is_empty() {
        return (fallback, vec![]);
    }
    let section = Section::RichTextSection { elements };
    (fallback, vec![Block::RichText { elements: vec![section] }])
}

/// The people a message mentions, in order, without repeats.
pub(crate) fn mentioned(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for token in text.split('<').skip(1).filter_map(|rest| rest.split_once('>')) {
        if let Some(user) = token.0.strip_prefix('@') {
            let id = user.split('|').next().unwrap_or_default().to_owned();
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// Slack text as plain text, with the people it mentions.
pub(crate) fn plain(text: &str, names: &HashMap<String, String>) -> (String, Vec<Mention>) {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&unescape(&rest[..start]));
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            rest = &rest[start..];
            break;
        };
        out.push_str(&token(&after[..end], names));
        rest = &after[end + 1..];
    }
    out.push_str(&unescape(rest));
    let mentions = mentioned(text)
        .into_iter()
        .map(|id| Mention {
            display_name: names.get(&id).cloned().unwrap_or_default(),
            user: id.into(),
        })
        .collect();
    (out, mentions)
}

fn token(token: &str, names: &HashMap<String, String>) -> String {
    let (target, label) = match token.split_once('|') {
        Some((target, label)) => (target, Some(unescape(label)).filter(|l| !l.is_empty())),
        None => (token, None),
    };
    if let Some(user) = target.strip_prefix('@') {
        return format!("@{}", names.get(user).cloned().or(label).unwrap_or(user.to_owned()));
    }
    if let Some(channel) = target.strip_prefix('#') {
        return format!("#{}", label.unwrap_or(channel.to_owned()));
    }
    if let Some(special) = target.strip_prefix('!') {
        // Group mentions and dates carry a label; @here and friends do not.
        return label
            .unwrap_or_else(|| format!("@{}", special.split('^').next().unwrap_or_default()));
    }
    let url = unescape(target);
    match label {
        Some(label) if !url.ends_with(&label) => format!("{label} ({url})"),
        Some(label) => label,
        None => url,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_become_readable_text() {
        let names = HashMap::from([("U1".to_owned(), "Ada".to_owned())]);
        let show = |text| plain(text, &names).0;
        assert_eq!(
            show("hi <@U1> and <@U2|bo>, a &lt;b&gt; &amp;amp;"),
            "hi @Ada and @bo, a <b> &amp;"
        );
        assert_eq!(show("<#C1|general> <!here> <!subteam^S1|@eng>"), "#general @here @eng");
        assert_eq!(show("<!date^1392734382^{date}|Feb 18>"), "Feb 18");
        assert_eq!(show("<https://a.b/?x=1&amp;y=2>"), "https://a.b/?x=1&y=2");
        assert_eq!(show("<https://a.b|docs> <http://a.b|a.b>"), "docs (https://a.b) a.b");
        assert_eq!(show("broken <@U1"), "broken <@U1");
        let (_, mentions) = plain("<@U1> <@U1> <@U3>", &names);
        let mentions: Vec<_> =
            mentions.iter().map(|m| (m.user.as_str(), m.display_name.as_str())).collect();
        assert_eq!(mentions, [("U1", "Ada"), ("U3", "")]);
    }
}
