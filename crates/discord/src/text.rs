//! Discord's message text: Markdown escaping and `<...>` tokens.
//!
//! Drafts are plain text, so anything Discord would format is escaped with a
//! backslash. Web addresses are left alone in both directions: a backslash
//! inside one would break the link.

use crate::wire::User;
use messaging_core::{Draft, Span};

/// Punctuation that starts formatting anywhere in a line.
const INLINE: &str = "\\*_`~|<[";

pub(crate) fn compose(draft: &Draft) -> String {
    let mut out = String::new();
    for span in draft.spans() {
        match span {
            Span::Text(text) => escape_into(&mut out, text),
            Span::Mention(mention) => out.push_str(&format!("<@{}>", mention.user)),
        }
    }
    out
}

/// The length of a web address at the start of `text`, or 0.
fn address(text: &str) -> usize {
    if text.starts_with("https://") || text.starts_with("http://") {
        text.find(|c: char| c.is_whitespace() || "<>".contains(c)).unwrap_or(text.len())
    } else {
        0
    }
}

fn escape_into(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let link = address(rest);
        if link > 0 {
            out.push_str(&rest[..link]);
            rest = &rest[link..];
            continue;
        }
        let line = &out[out.rfind('\n').map_or(0, |at| at + 1)..];
        let starts_line = line.trim_start().is_empty();
        // Quotes, headings and lists only count at the start of a line, and a
        // numbered list needs digits before its dot.
        let numbered = c == '.'
            && !line.trim_start().is_empty()
            && line.trim_start().chars().all(|c| c.is_ascii_digit());
        if INLINE.contains(c) || (starts_line && ">#-+".contains(c)) || numbered {
            out.push('\\');
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
}

/// Discord text as plain text. Backslash escapes are undone except in code,
/// where Discord shows them.
pub(crate) fn plain(text: &str, mentions: &[User]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let taken = match c {
            '\\' => match rest[1..].chars().next() {
                Some(next) if next.is_ascii_punctuation() => {
                    out.push(next);
                    2
                }
                _ => 0,
            },
            '`' => {
                let ticks = rest.len() - rest.trim_start_matches('`').len();
                let end = rest[ticks..].find(&rest[..ticks]).map(|at| ticks + at + ticks);
                let end = end.unwrap_or(ticks);
                out.push_str(&rest[..end]);
                end
            }
            '<' => {
                match rest.find('>').and_then(|end| Some((end, token(&rest[1..end], mentions)?))) {
                    Some((end, shown)) => {
                        out.push_str(&shown);
                        end + 1
                    }
                    None => 0,
                }
            }
            'h' => {
                let link = address(rest);
                out.push_str(&rest[..link]);
                link
            }
            _ => 0,
        };
        if taken == 0 {
            out.push(c);
        }
        rest = &rest[taken.max(c.len_utf8())..];
    }
    out
}

pub(crate) fn name(user: &User) -> &str {
    user.global_name.as_deref().unwrap_or(&user.username)
}

fn token(token: &str, mentions: &[User]) -> Option<String> {
    let number = |id: &str| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit());
    if let Some(role) = token.strip_prefix("@&").filter(|id| number(id)) {
        return Some(format!("@role-{role}"));
    }
    if let Some(user) = token.strip_prefix('@') {
        let id = user.strip_prefix('!').unwrap_or(user);
        let known = mentions.iter().find(|u| u.id == id).map(name);
        return number(id).then(|| format!("@{}", known.unwrap_or(id)));
    }
    if let Some(channel) = token.strip_prefix('#').filter(|id| number(id)) {
        return Some(format!("#{channel}"));
    }
    if let Some(time) = token.strip_prefix("t:") {
        let seconds = time.split(':').next()?.parse().ok()?;
        let time = chrono::DateTime::from_timestamp(seconds, 0)?;
        return Some(time.format("%Y-%m-%d %H:%M UTC").to_string());
    }
    if token.starts_with("https://") || token.starts_with("http://") {
        // `<url>` is a link without a preview.
        return Some(token.to_owned());
    }
    // `:name:id` or `a:name:id`: a server's own emoji.
    let (_, emoji) = token.split_once(':')?;
    let (name, id) = emoji.split_once(':')?;
    number(id).then(|| format!(":{name}:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_is_undone_and_links_survive() {
        for text in [
            "*a* _b_ ~~c~~ ||d|| `e` ```f```",
            "> quote\n# title\n- item\n1. first\n  - deep",
            r"C:\temp\*.txt ¯\_(ツ)_/¯ \\",
            "see https://a.b/x_y_z*?q=[1] and <@123> <#4> <:x:5>",
            "2 - 1 > 0. #1 is 3.5",
        ] {
            let sent = compose(&Draft::text(text));
            assert_eq!(plain(&sent, &[]), text, "{sent}");
        }
        assert_eq!(compose(&Draft::text("https://a.b/x_y")), "https://a.b/x_y");
        assert_eq!(compose(&Draft::text("# a_b")), r"\# a\_b");
        assert_eq!(compose(&Draft::text("10. x")), r"10\. x");
    }

    #[test]
    fn tokens_become_readable_text() {
        let ada = User { id: "7".into(), username: "ada".into(), ..User::default() };
        let show = |text| plain(text, std::slice::from_ref(&ada));
        assert_eq!(show("<@7> <@!7> <@8> <@&9> <#3>"), "@ada @ada @8 @role-9 #3");
        assert_eq!(
            show("<a:wave:12> <t:0:R> <https://a.b>"),
            ":wave: 1970-01-01 00:00 UTC https://a.b"
        );
        assert_eq!(show(r"`a\*b` a\*b <b> 1 < 2"), r"`a\*b` a*b <b> 1 < 2");
    }
}
