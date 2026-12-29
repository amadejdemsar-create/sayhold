//! What a reply sounds like, and what a spoken sentence means.

use std::sync::LazyLock;

use regex::Regex;
use unicode_segmentation::UnicodeSegmentation;
use whatlang::{Detector, Lang};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// Turns Markdown into something that can be read aloud.
fn clean(text: &str) -> String {
    static STEPS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (r"(?s)<oai-mem-citation>.*", ""),
            (r"(?s)```.*?(?:```|\z)", " "),
            (r"!?\[([^\]]*)\]\([^)]*\)", "$1"),
            (r"https?://\S+|(?:^|\s)/[A-Za-z0-9_./-]+", " "),
            (r"(?m)^[ |:-]*\|.*$", ""),
            (r"[*#_`>|]", ""),
            (r"\p{Extended_Pictographic}|\x{FE0F}", ""),
            ("⌃", " Control "),
            ("⌥", " Option "),
            ("⌘", " Command "),
            ("⇧", " Shift "),
            ("[«»“”„]", "\""),
            ("[’‘]", "'"),
            ("[–—]", ", "),
            (r#"[^\p{Latin}\p{M}0-9 .,!?'"():;%+\-\s]"#, " "),
            (r"\s+", " "),
        ]
        .map(|(pattern, with)| (re(pattern), with))
        .into()
    });
    let mut out = text.to_owned();
    for (pattern, with) in STEPS.iter() {
        out = pattern.replace_all(&out, *with).into_owned();
    }
    out.trim().to_owned()
}

/// Cuts a reply into lines of up to 175 characters, at sentence ends where possible.
pub fn parts(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let size = |line: &str| line.chars().count();
    for sentence in clean(text).split_sentence_bounds() {
        for word in sentence.split_whitespace().filter(|word| size(word) <= 170) {
            match lines.last_mut() {
                Some(last) if size(last) + size(word) < 175 => {
                    last.push(' ');
                    last.push_str(word);
                }
                _ => lines.push(word.to_owned()),
            }
        }
        // Long enough to stand alone, so the next sentence starts a new line.
        if lines.last().is_some_and(|last| size(last) > 60) {
            lines.push(String::new());
        }
    }
    lines.into_iter().map(|line| line.trim().to_owned()).filter(|line| !line.is_empty()).collect()
}

/// Which of the languages in the settings a reply is in. The first one when it cannot be told.
pub fn language(text: &str, spoken: &[String]) -> String {
    let find = |code: &str| {
        let name = match code {
            "ar" => "ara",
            "bg" => "bul",
            "ca" => "cat",
            "cs" => "ces",
            "da" => "dan",
            "de" => "deu",
            "el" => "ell",
            "en" => "eng",
            "es" => "spa",
            "et" => "est",
            "fi" => "fin",
            "fr" => "fra",
            "he" => "heb",
            "hi" => "hin",
            "hr" | "bs" | "sr" => "hrv",
            "hu" => "hun",
            "id" => "ind",
            "it" => "ita",
            "ja" => "jpn",
            "ko" => "kor",
            "lt" => "lit",
            "lv" => "lav",
            "mk" => "mkd",
            "nl" => "nld",
            "no" => "nob",
            "pl" => "pol",
            "pt" => "por",
            "ro" => "ron",
            "ru" => "rus",
            "sk" => "slk",
            "sl" => "slv",
            "sv" => "swe",
            "tr" => "tur",
            "uk" => "ukr",
            "vi" => "vie",
            "zh" => "cmn",
            _ => return None,
        };
        Lang::from_code(name)
    };
    let known: Vec<Lang> = spoken.iter().filter_map(|code| find(code)).collect();
    let found = if known.len() > 1 { Detector::with_allowlist(known).detect_lang(text) } else { None };
    let of = found.and_then(|found| spoken.iter().find(|code| find(code) == Some(found)));
    of.or(spoken.first()).cloned().unwrap_or_else(|| "en".into())
}

fn words(text: &str) -> Vec<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}]+"));
    WORD.find_iter(&text.to_lowercase()).map(|m| m.as_str().to_owned()).collect()
}

#[derive(Debug, PartialEq)]
pub enum Said {
    Off,
    Skip,
    Prompt,
}

/// Decides what a sentence heard in hands-free mode means. `reference` is the reply that was playing.
pub fn classify(heard: &str, reference: &str) -> Said {
    match words(heard).join(" ").as_str() {
        "stop listening"
        | "turn off hands free"
        | "nehaj poslušati"
        | "nehaj poslušat"
        | "izklopi mikrofon"
        | "ugasni mikrofon" => Said::Off,
        "stop" | "utihni" | "nehaj" | "tišina" | "ustavi" | "dovolj" | "nehaj govoriti" | "nehaj govorit" | "stop speaking" => {
            Said::Skip
        }
        _ if acceptable(heard, reference) => Said::Prompt,
        _ => Said::Skip,
    }
}

/// Refuses what recognisers invent from silence, stuck repetitions, and the echo of our own reply.
fn acceptable(heard: &str, reference: &str) -> bool {
    let (tokens, reference) = (words(heard), words(reference));
    let flat = tokens.join(" ");
    let invented = [
        "thank you for watching",
        "thanks for watching",
        "youtube",
        "hvala za ogled",
        "subscribe",
        "music",
        "applause",
        "silence",
    ];
    if flat.is_empty() || invented.contains(&flat.as_str()) || repeats(&tokens) {
        return false;
    }
    if reference.is_empty() {
        return true;
    }
    let known = tokens.iter().filter(|w| reference.contains(w)).count();
    let echo = format!(" {} ", reference.join(" ")).contains(&format!(" {flat} "));
    !(echo || tokens.len() >= 4 && known as f64 / tokens.len() as f64 > 0.8)
}

/// The same phrase of up to 65 characters four times in a row.
fn repeats(tokens: &[String]) -> bool {
    (0..tokens.len()).any(|from| {
        (1..=(tokens.len() - from) / 4).any(|size| {
            let phrase = &tokens[from..from + size];
            phrase.iter().map(|w| w.chars().count() + 1).sum::<usize>() <= 66
                && (1..4).all(|n| &tokens[from + n * size..from + (n + 1) * size] == phrase)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_commands() {
        assert_eq!(classify("Ustavi!", ""), Said::Skip);
        assert_eq!(classify("Izklopi mikrofon.", "izklopi mikrofon"), Said::Off);
        assert_eq!(classify("Stop speaking", ""), Said::Skip);
        assert_eq!(classify("Ustavi in povej drugače", ""), Said::Prompt);
    }

    #[test]
    fn languages() {
        let spoken = ["en", "sl", "de"].map(str::to_owned);
        for (text, code) in [
            ("Živjo, kako ti lahko danes pomagam?", "sl"),
            ("Your next reply will play automatically.", "en"),
            ("Die Prüfung ist fertig, alles ist in Ordnung.", "de"),
            ("", "en"),
        ] {
            assert_eq!(language(text, &spoken), code, "{text}");
        }
        assert_eq!(language("Vse je narejeno.", &["sl".into()]), "sl");
        assert_eq!(language("Hello", &[]), "en");
    }

    #[test]
    fn echoes_and_inventions_are_refused() {
        for heard in ["Youtube Youtube Youtube Youtube what now", "thanks for watching", "hello there", "", "?!"] {
            assert!(!acceptable(heard, "hello there"), "{heard}");
        }
        assert!(!acceptable("go on then go on then go on then go on then", ""));
        assert!(acceptable("go on then go on then go on then", ""));
        assert!(acceptable("Can you open my tasks?", "Here is your project"));
    }

    #[test]
    fn markdown_is_not_read_aloud() {
        let lines = parts("**Done.** See [the page](https://a.org/x) and `code` 🟡\n```\nlet x = 1\n```\n| a | b |\n/home/x/y");
        assert_eq!(lines, ["Done. See the page and code"]);
        assert!(parts("```only code```").is_empty());
        assert!(parts(&"Word ".repeat(100)).iter().all(|line| line.chars().count() < 175));
    }
}
