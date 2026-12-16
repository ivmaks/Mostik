//! Messages found by other forms of the words asked for. Telemost takes the words of a search as they are
//! written, only the last one by its start: «крокодила» does not find «крокодилов».

/// What a word may end with, its other forms differing in it only: nouns and adjectives, then verbs, then
/// English.
const ENDINGS: [&[&str]; 3] = [
    &[
        "", "а", "е", "и", "й", "о", "у", "ы", "ь", "ю", "я", "ам", "ах", "ая", "ев", "ее", "ей", "ем", "ие", "ий",
        "им", "их", "ию", "ия", "ов", "ое", "ой", "ом", "ою", "ую", "ые", "ый", "ым", "ых", "ью", "юю", "ям", "ях",
        "яя", "ами", "его", "ему", "ием", "ими", "иях", "ого", "ому", "ыми", "ями", "иями",
    ],
    &[
        "л", "ла", "ли", "ло", "ть", "ет", "ут", "ют", "ит", "ат", "ят", "ал", "ил", "ел", "ала", "али", "ать", "ила",
        "или", "ить", "ела", "ели", "еть", "ешь", "ишь", "ите", "ете",
    ],
    &["s", "e", "es", "ed", "ing", "y", "ies"],
];

fn ending(s: &str) -> bool {
    ENDINGS.iter().any(|list| list.contains(&s))
}

/// The least that all forms of a word start with.
const START: usize = 3;

fn words(text: &str) -> Vec<String> {
    let folded = text.to_lowercase().replace('ё', "е");
    let words = folded.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    words.map(str::to_owned).collect()
}

/// The places to split `word` at into a start and an ending, the longest ending first.
fn splits(word: &str) -> impl Iterator<Item = usize> {
    let from = word.char_indices().map(|(i, _)| i).chain([word.len()]);
    from.skip(START).filter(|&i| ending(&word[i..]))
}

fn same_word(a: &str, b: &str) -> bool {
    a == b || splits(a).any(|i| b.strip_prefix(&a[..i]).is_some_and(ending))
}

/// What to ask for when nothing has been found by `query`: the start of its longest word. `None` when that
/// would find the same.
pub fn wider(query: &str) -> Option<String> {
    let asked = words(query);
    let starts = asked.iter().filter_map(|w| splits(w).next().map(|i| &w[..i]));
    let longest = starts.max_by_key(|s| s.chars().count())?;
    (asked != [longest]).then(|| longest.to_owned())
}

/// Whether `text` has every word of `query` in some form.
pub fn has(text: &str, query: &str) -> bool {
    let text = words(text);
    words(query).iter().all(|w| text.iter().any(|t| same_word(w, t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_found_by_its_other_forms() {
        for (query, start, text) in [
            ("крокодила", "крокод", "Искали крокодилов, нашли двух"),
            ("Коля", "кол", "Отправил Коле письмо"),
            ("Коля письмо", "письм", "Отправил Коле письмо"),
            ("синего трактора", "трактор", "Синий трактор едет"),
            ("отправила", "отправ", "Надо отправить отчёт"),
            ("деплоя", "депло", "Упал деплой"),
            ("зелёного", "зелен", "Зеленый крокодил"),
            ("stories", "stor", "One story"),
        ] {
            assert_eq!(wider(query).as_deref(), Some(start), "{query}");
            assert!(has(text, query), "{query}");
        }
    }

    #[test]
    fn another_word_that_starts_the_same_is_not_one() {
        assert!(!has("Коллеги, привет", "Коля"));
        assert!(!has("Отправил письмо", "Коля письмо"));
        // The server has looked by these as they are.
        assert_eq!(wider("крокод"), None);
        assert_eq!(wider("NU1301"), None);
        assert_eq!(wider("да"), None);
        assert_eq!(wider("!"), None);
    }
}
