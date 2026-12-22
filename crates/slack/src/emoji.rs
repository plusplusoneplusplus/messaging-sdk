//! Slack names reactions (`thumbsup::skin-tone-3`); the shared model uses the
//! emoji itself. Custom workspace emoji have no character and keep their name.

const TONES: [char; 5] = ['\u{1F3FB}', '\u{1F3FC}', '\u{1F3FD}', '\u{1F3FE}', '\u{1F3FF}'];

/// The Slack name for an emoji or an already valid name.
pub(crate) fn to_name(key: &str) -> Option<String> {
    let tone = TONES.iter().position(|tone| key.contains(*tone));
    let plain: String = key.chars().filter(|c| !TONES.contains(c)).collect();
    if let Some(name) = emojis::get(&plain).and_then(|e| e.shortcode()) {
        return Some(match tone {
            Some(tone) => format!("{name}::skin-tone-{}", tone + 2),
            None => name.to_owned(),
        });
    }
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "_+-':".contains(c);
    (!key.is_empty() && key.len() <= 100 && key.chars().all(valid)).then(|| key.to_owned())
}

/// The emoji for a Slack name, or the name when there is none.
pub(crate) fn from_name(name: &str) -> String {
    let (base, tone) = match name.split_once("::skin-tone-") {
        Some((base, tone)) => (base, tone.parse::<usize>().ok()),
        None => (name, None),
    };
    let Some(emoji) = emojis::get_by_shortcode(base) else { return name.to_owned() };
    match tone.and_then(|tone| TONES.get(tone.checked_sub(2)?)) {
        // The tone follows the first character of the emoji.
        Some(tone) => {
            let mut chars = emoji.as_str().chars();
            let first = chars.next().unwrap_or_default();
            let rest: String = chars.filter(|c| *c != '\u{FE0F}').collect();
            format!("{first}{tone}{rest}")
        }
        None => emoji.as_str().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_emoji_round_trip() {
        for key in ["👍", "🎉", "👋🏽", "❤️", "👀", "✅"] {
            assert_eq!(from_name(&to_name(key).unwrap()), key);
        }
        assert_eq!(from_name("thumbsup"), "👍");
        assert_eq!(to_name("party_parrot").as_deref(), Some("party_parrot"));
        assert_eq!(from_name("party_parrot"), "party_parrot");
        assert_eq!(to_name("not a name"), None);
        assert_eq!(to_name(""), None);
    }
}
