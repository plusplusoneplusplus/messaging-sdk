//! Text with entities: positions count UTF-16 code units, and formatting is
//! separate from the text, so nothing needs escaping.

use crate::wire::{Entity, User};
use messaging_core::{Draft, Mention, Span};

pub(crate) fn name(user: &User) -> String {
    match &user.last_name {
        Some(last) => format!("{} {last}", user.first_name),
        None => user.first_name.clone(),
    }
}

/// The text and an entity for each mention. `None` if a mention is not a
/// Telegram user id.
pub(crate) fn compose(draft: &Draft) -> Option<(String, Vec<Entity>)> {
    let (mut text, mut entities, mut offset) = (String::new(), vec![], 0);
    for span in draft.spans() {
        let part = match span {
            Span::Text(part) => part.to_owned(),
            Span::Mention(mention) => {
                let shown = format!("@{}", mention.display_name);
                entities.push(Entity {
                    kind: "text_mention".into(),
                    offset,
                    length: shown.encode_utf16().count(),
                    url: None,
                    user: Some(User {
                        id: mention.user.as_str().parse().ok().filter(|id| *id > 0)?,
                        first_name: mention.display_name.clone(),
                        ..User::default()
                    }),
                });
                shown
            }
        };
        offset += part.encode_utf16().count();
        text.push_str(&part);
    }
    Some((text, entities))
}

/// Telegram text as plain text: links hidden behind words are written out.
pub(crate) fn plain(text: &str, entities: &[Entity]) -> String {
    let mut links: Vec<_> = entities
        .iter()
        .filter_map(|e| Some((e.offset.checked_add(e.length)?, e.url.as_deref()?)))
        .collect();
    links.sort_by_key(|(end, _)| *end);
    let mut out = String::with_capacity(text.len());
    let mut links = links.into_iter().peekable();
    let mut at = 0;
    for c in text.chars() {
        out.push(c);
        at += c.len_utf16();
        while let Some((_, url)) = links.next_if(|(end, _)| *end <= at) {
            out.push_str(&format!(" ({url})"));
        }
    }
    out
}

fn slice(text: &str, entity: &Entity) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().skip(entity.offset).take(entity.length).collect();
    String::from_utf16(&units).ok()
}

/// People the text names. A plain `@username` says nothing about the id, so
/// only the bot's own name is recognised there.
pub(crate) fn mentions(text: &str, entities: &[Entity], me: &User) -> Vec<Mention> {
    let find = |entity: &Entity| match entity.kind.as_str() {
        "text_mention" => entity.user.clone(),
        "mention" => {
            let named = slice(text, entity)?;
            let mine = me.username.as_deref()?;
            named.strip_prefix('@')?.eq_ignore_ascii_case(mine).then(|| me.clone())
        }
        _ => None,
    };
    entities
        .iter()
        .filter_map(find)
        .map(|user| Mention { user: user.id.to_string().into(), display_name: name(&user) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(kind: &str, offset: usize, length: usize) -> Entity {
        Entity { kind: kind.into(), offset, length, url: None, user: None }
    }

    #[test]
    fn positions_count_utf16_units() {
        let mention = Mention { user: "7".into(), display_name: "Zoë 👋".into() };
        let draft = Draft { mentions: vec![mention], ..Draft::text("👋🏽 @Zoë 👋!") };
        let (text, entities) = compose(&draft).unwrap();
        assert_eq!(text, "👋🏽 @Zoë 👋!");
        assert_eq!((entities[0].offset, entities[0].length), (5, 7));
        let me = User { id: 1, username: Some("CocBot".into()), ..User::default() };
        assert_eq!(mentions(&text, &entities, &me)[0].user.as_str(), "7");
        let named = mentions(
            "👋 @cocbot @other",
            &[entity("mention", 3, 7), entity("mention", 11, 6)],
            &me,
        );
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].user.as_str(), "1");
    }

    #[test]
    fn hidden_links_are_written_out() {
        let link = |offset, length| Entity {
            url: Some("https://a.b".into()),
            ..entity("text_link", offset, length)
        };
        assert_eq!(
            plain("👋 docs, end", &[link(9, 3), link(3, 4)]),
            "👋 docs (https://a.b), end (https://a.b)"
        );
        assert_eq!(plain("x", &[link(usize::MAX, 9), entity("bold", 0, 1)]), "x");
    }
}
