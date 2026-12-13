//! Text matching shared by backends, so every store finds and highlights
//! the same thing.

/// The text around the first case-insensitive match of `needle`, with the
/// match's character span inside it.
pub fn snippet(text: &str, needle: &[char]) -> Option<(String, (usize, usize))> {
    const CONTEXT: usize = 40;
    let chars: Vec<char> = text.chars().collect();
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());
    let start = (0..chars.len()).find(|&i| {
        i + needle.len() <= chars.len() && needle.iter().zip(&chars[i..]).all(|(n, c)| same(*n, *c))
    })?;
    let from = start.saturating_sub(CONTEXT);
    let to = (start + needle.len() + CONTEXT).min(chars.len());
    let snippet: String = chars[from..to].iter().collect();
    Some((snippet, (start - from, start - from + needle.len())))
}
