//! Messages found by other forms of the words asked for. Telemost takes the words of a search as they are
//! written, only the last one by its start: «крокодила» does not find «крокодилов».

/// What a word may end with, by kind: its other forms differ from it in an ending of the same kind. Nouns
/// and adjectives; verbs, each ending also with «ся» or «сь» («пишу» and «работаю» share theirs with
/// nouns); English words as they are, with a silent «e», with a «y».
const NOUNS: &[&str] = &[
    "", "а", "е", "и", "й", "о", "у", "ы", "ь", "ю", "я", "ам", "ах", "ая", "ев", "ее", "ей", "ем", "ие", "ий", "им",
    "их", "ию", "ия", "ов", "ое", "ой", "ом", "ою", "ую", "ые", "ый", "ым", "ых", "ью", "юю", "ям", "ях", "яя", "ами",
    "его", "ему", "ием", "ими", "иях", "ого", "ому", "ыми", "ями", "иями",
];
const VERBS: &[&str] = &[
    "у", "ю", "л", "ла", "ли", "ло", "ть", "ет", "ут", "ют", "ит", "ат", "ят", "ал", "ил", "ел", "ала", "али", "ать",
    "ила", "или", "ить", "ела", "ели", "еть", "ешь", "ишь", "ите", "ете", "ем", "им",
];
const ENGLISH: [&[&str]; 3] = [
    &["", "s", "es", "ed", "ing"],
    &["e", "es", "ed", "ing"],
    &["y", "ies", "ied", "ying"],
];

/// The kinds of ending above, one bit each.
const NOUN: u8 = 1;
const VERB: u8 = 2;
const PLAIN: u8 = 4;

/// The longest ending, in letters: a longer rest of a word is none.
const ENDING_MAX: usize = 5;

/// The kinds of ending `s` is one of; none when it is no ending. Its cost does not grow with a long
/// `s`: a long pasted word is split at every letter.
fn kinds(s: &str) -> u8 {
    if s.chars().nth(ENDING_MAX).is_some() {
        return 0;
    }
    let mut kinds = 0;
    if NOUNS.contains(&s) {
        kinds |= NOUN;
    }
    let verb = ["ся", "сь"].iter().find_map(|r| s.strip_suffix(r)).unwrap_or(s);
    if VERBS.contains(&verb) {
        kinds |= VERB;
    }
    for (i, list) in ENGLISH.iter().enumerate() {
        if list.contains(&s) {
            kinds |= PLAIN << i;
        }
    }
    kinds
}

/// The least that all forms of a word start with.
const START: usize = 3;

/// Whether `stem` with `rest` is an English word with the last letter of the stem doubled before
/// «ing» or «ed»: «running» is «run».
fn doubles(stem: &str, rest: &str) -> bool {
    stem.chars().last().is_some_and(|last| {
        last.is_ascii_alphabetic()
            && !"aeiouy".contains(last)
            && rest.strip_prefix(last).is_some_and(|e| matches!(e, "ing" | "ed"))
    })
}

fn words(text: &str) -> Vec<String> {
    let folded = text.to_lowercase().replace('ё', "е");
    let words = folded.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    words.map(str::to_owned).collect()
}

/// A word asked for, and what its forms start with, each with the kinds of ending that may follow.
struct Word {
    whole: String,
    stems: Vec<(String, u8)>,
}

impl Word {
    fn new(whole: String) -> Self {
        let mut stems = Vec::new();
        let at = whole.char_indices().map(|(i, _)| i).chain([whole.len()]);
        for i in at.skip(START) {
            let (stem, ending) = whole.split_at(i);
            let kinds = kinds(ending);
            if kinds == 0 {
                continue;
            }
            // «running» is «run» with its last letter doubled.
            if matches!(ending, "ing" | "ed")
                && stem.len() > START
                && stem.ends_with(|c: char| c.is_ascii_alphabetic())
                && doubles(&stem[..stem.len() - 1], &whole[i - 1..])
            {
                stems.push((stem[..stem.len() - 1].to_owned(), PLAIN));
            }
            stems.push((stem.to_owned(), kinds));
        }
        Self { whole, stems }
    }

    /// The least that all its forms start with.
    fn start(&self) -> Option<&str> {
        self.stems.iter().map(|(s, _)| s.as_str()).min_by_key(|s| s.len())
    }

    /// Whether `word` is one of its forms.
    fn is(&self, word: &str) -> bool {
        word == self.whole
            || self.stems.iter().any(|(stem, k)| {
                word.strip_prefix(stem.as_str())
                    .is_some_and(|rest| kinds(rest) & k != 0 || (k & PLAIN != 0 && doubles(stem, rest)))
            })
    }
}

/// The words of a search, ready to be looked for in many texts.
pub struct Forms(Vec<Word>);

impl Forms {
    pub fn new(query: &str) -> Self {
        Self(words(query).into_iter().map(Word::new).collect())
    }

    /// What to ask for when nothing has been found by the query: the start of its longest word. `None`
    /// when that would find the same.
    pub fn wider(&self) -> Option<String> {
        let longest = self
            .0
            .iter()
            .filter_map(Word::start)
            .max_by_key(|s| s.chars().count())?;
        let same = matches!(&self.0[..], [only] if only.whole == longest);
        (!same).then(|| longest.to_owned())
    }

    /// Whether `text` has every word of the query in some form.
    pub fn in_text(&self, text: &str) -> bool {
        let text = words(text);
        self.0.iter().all(|w| text.iter().any(|t| w.is(t)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wider(query: &str) -> Option<String> {
        Forms::new(query).wider()
    }

    fn has(text: &str, query: &str) -> bool {
        Forms::new(query).in_text(text)
    }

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
            ("running", "run", "Run it again"),
            ("договорились", "договор", "Надо договориться"),
            ("stored", "stor", "The store is closed"),
            ("пишет", "пиш", "Я пишу отчёт"),
            ("работает", "работа", "Я работаю дома"),
            ("пишу", "пиш", "Он пишет отчёт"),
            ("работаю", "работа", "Она работает дома"),
            ("делаем", "дела", "Кто делает отчёт"),
        ] {
            assert_eq!(wider(query).as_deref(), Some(start), "{query}");
            assert!(has(text, query), "{query}");
        }
        assert!(has("They run", "runs") && has("We are running", "we run"));
    }

    #[test]
    fn another_word_that_starts_the_same_is_not_one() {
        assert!(!has("Коллеги, привет", "Коля"));
        assert!(!has("Отправил письмо", "Коля письмо"));
        // Endings of other kinds: a plural is no silent «e», a noun no verb.
        assert!(!has("The store is closed", "stories"));
        assert!(!has("Новый котёл", "коты"));
        assert!(!has("Rune stones", "running"));
        // The server has looked by these as they are.
        assert_eq!(wider("крокод"), None);
        assert_eq!(wider("NU1301"), None);
        assert_eq!(wider("да"), None);
        assert_eq!(wider("!"), None);
    }

    /// A long pasted word is no slower to look for than its length: each split looks at a few letters.
    #[test]
    fn a_long_word_is_split_in_linear_time() {
        let long = "a1".repeat(100_000);
        let started = std::time::Instant::now();
        assert!(has(&long, &long) && !has("a1", &long));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
