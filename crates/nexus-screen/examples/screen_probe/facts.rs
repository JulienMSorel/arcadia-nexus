//! What the processes tell each other, and what the report is made of:
//! `key=value` lines (pure).

use std::collections::BTreeMap;

/// The answer to one yes/no question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// Something happened, but it does not prove either answer.
    Unclear,
    NotTested,
}

impl Answer {
    pub fn word(self) -> &'static str {
        match self {
            Answer::Yes => "yes",
            Answer::No => "no",
            Answer::Unclear => "unclear",
            Answer::NotTested => "not-tested",
        }
    }

    fn from_word(word: &str) -> Answer {
        match word {
            "yes" => Answer::Yes,
            "no" => Answer::No,
            "unclear" => Answer::Unclear,
            _ => Answer::NotTested,
        }
    }
}

impl From<bool> for Answer {
    fn from(yes: bool) -> Answer {
        if yes {
            Answer::Yes
        } else {
            Answer::No
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts(BTreeMap<String, String>);

impl Facts {
    /// Stores a value; line breaks would break the format, so they become
    /// spaces.
    pub fn set(&mut self, key: &str, value: impl ToString) {
        let value = value.to_string().replace(['\r', '\n'], " ");
        self.0.insert(key.to_string(), value.trim().to_string());
    }

    pub fn answer(&mut self, key: &str, answer: impl Into<Answer>) {
        self.set(key, answer.into().word());
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn number<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.get(key)?.parse().ok()
    }

    /// The answer stored under `key`; `NotTested` when there is none.
    pub fn answered(&self, key: &str) -> Answer {
        self.get(key).map_or(Answer::NotTested, Answer::from_word)
    }

    /// Adds a short code to a comma-separated list, once.
    pub fn note(&mut self, key: &str, code: &str) {
        let mut all: Vec<&str> = self.get(key).map_or(vec![], |v| v.split(',').collect());
        if !all.contains(&code) {
            all.push(code);
            let joined = all.join(",");
            self.set(key, joined);
        }
    }

    pub fn notes(&self, key: &str) -> Vec<&str> {
        self.get(key).map_or(vec![], |v| v.split(',').collect())
    }

    pub fn merge(&mut self, other: Facts) {
        self.0.extend(other.0);
    }

    pub fn to_text(&self) -> String {
        self.0.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
    }

    /// Lines without `=` are ignored.
    pub fn from_text(text: &str) -> Facts {
        Facts(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip() {
        let mut f = Facts::default();
        f.set("gpu", "Card = 3\r\nTi");
        f.answer("uac.keyboard", true);
        f.set("fps", 59.5);
        f.note("uac.notes", "a");
        f.note("uac.notes", "b");
        f.note("uac.notes", "a");
        let back = Facts::from_text(&f.to_text());
        assert_eq!(back, f);
        assert_eq!(back.get("gpu"), Some("Card = 3  Ti"));
        assert_eq!(back.answered("uac.keyboard"), Answer::Yes);
        assert_eq!(back.number::<f64>("fps"), Some(59.5));
        assert_eq!(back.notes("uac.notes"), ["a", "b"]);
    }

    #[test]
    fn missing_or_odd_is_not_tested() {
        let f = Facts::from_text("noise\nx=perhaps\n");
        assert_eq!(f.answered("x"), Answer::NotTested);
        assert_eq!(f.answered("y"), Answer::NotTested);
        assert_eq!(f.number::<u32>("x"), None);
        assert!(f.notes("y").is_empty());
    }

    #[test]
    fn answers_survive_as_words() {
        for a in [Answer::Yes, Answer::No, Answer::Unclear, Answer::NotTested] {
            let mut f = Facts::default();
            f.answer("k", a);
            assert_eq!(f.answered("k"), a);
        }
    }

    #[test]
    fn merge_replaces() {
        let mut a = Facts::from_text("x=1\ny=1\n");
        a.merge(Facts::from_text("y=2\n"));
        assert_eq!(a.to_text(), "x=1\ny=2\n");
    }
}
