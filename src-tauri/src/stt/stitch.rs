//! Puts speech back together that had to be cut while somebody was still talking.
//!
//! Without a pause to cut at, the cut lands inside a phrase or a word. Whisper does not
//! leave such a phrase open: it makes up an ending ("while also de|scribing the
//! remaining problems" became "while also discussing the feedback about performance").
//! The same audio decoded with what follows the cut shows which words were really said.

use std::ops::Range;

/// A word, or a single character in scripts without spaces
struct Token {
    text: String,
    range: Range<usize>,
}

/// Tokens of `text`, without case and punctuation
fn tokens(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut in_word = false;
    for (at, c) in text.char_indices() {
        // "don't" is one word
        if in_word && matches!(c, '\'' | '’') {
            continue;
        }
        if !c.is_alphanumeric() {
            in_word = false;
            continue;
        }
        let end = at + c.len_utf8();
        let spaced = is_spaced(c);
        match tokens.last_mut() {
            Some(word) if in_word && spaced => {
                word.text.extend(c.to_lowercase());
                word.range.end = end;
            }
            _ => tokens.push(Token {
                text: c.to_lowercase().collect(),
                range: at..end,
            }),
        }
        in_word = spaced;
    }
    tokens
}

/// Whether words are separated by spaces in the script of `c` (Latin and its relatives,
/// as opposed to kana and kanji)
fn is_spaced(c: char) -> bool {
    c < '\u{2e80}'
}

/// `cut` is the text of an utterance up to the cut, `whole` that of the same audio and
/// some more. Returns the part of `cut` that `whole` agrees with, and how `whole` goes
/// on from there. None if the two are too different to compare, or `whole` has nothing
/// to say in place of what `cut` ends with.
pub fn split_at_cut<'a>(cut: &'a str, whole: &'a str) -> Option<(&'a str, &'a str)> {
    // One word heard differently is made up for by three that match again; an invented
    // ending never gets there
    const MATCH: i32 = 1;
    const MISS: i32 = -2;

    let (a, b) = (tokens(cut), tokens(whole));
    // Best alignment of any beginning of `cut` with any beginning of `whole`
    let mut best = (0, 0, 0);
    let mut above: Vec<i32> = (0..=b.len() as i32).map(|j| j * MISS).collect();
    for (i, word) in a.iter().enumerate() {
        let mut row = vec![above[0] + MISS];
        for (j, other) in b.iter().enumerate() {
            let step = if word.text == other.text { MATCH } else { MISS };
            let score = (above[j] + step)
                .max(above[j + 1] + MISS)
                .max(row[j] + MISS);
            if score > best.0 {
                best = (score, i + 1, j + 1);
            }
            row.push(score);
        }
        above = row;
    }

    let (_, kept, matched) = best;
    // A loop can make either of them many times too long
    if kept * 2 < a.len().min(b.len()) || kept == 0 {
        return None;
    }
    let rest = b.get(matched).map(|next| &whole[next.range.start..]);
    if kept == a.len() {
        return Some((cut, rest.unwrap_or_default()));
    }
    Some((&cut[..a[kept - 1].range.end], rest?))
}

/// `text` is what was heard from the cut on, `expected` how the audio across the cut
/// went on. Repairs the first words of `text`, which may have lost their beginning or
/// have been heard on both sides of the cut.
pub fn repair_start(text: &str, expected: &str) -> String {
    let (a, b) = (tokens(text), tokens(expected));
    // (how many tokens may be wrong, how many must match after them)
    let (reach, run) = match b.first() {
        Some(t) if t.text.chars().all(is_spaced) => (2, 3),
        Some(_) => (5, 5),
        None => return text.to_string(),
    };
    let same = |i: usize, j: usize| {
        a.len() >= i + run && b.len() >= j + run && (0..run).all(|k| a[i + k].text == b[j + k].text)
    };
    let found = (0..=2 * reach)
        .flat_map(|off| (0..=off).map(move |i| (i, off - i)))
        .find(|&(i, j)| i <= reach && j <= reach && same(i, j));
    match found {
        Some((i, j)) if (i, j) != (0, 0) => {
            let missed = &expected[b[0].range.start..b[j].range.start];
            format!("{missed}{}", &text[a[i].range.start..])
        }
        _ => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // What the app logged for one and the same sentence, cut at 10s and at 12s
    const WHOLE: &str = "Today I would like to walk through the results of the customer survey and explain how the engineering team responded to the feedback about performance and memory usage while also describing the remaining problems that we want to invent.";
    const HEARD: &str = "Today I would like to walk through the results of the customer survey and explain how the engineering team responded to the feedback about performance and memory usage while also";

    #[test]
    fn an_invented_ending_is_dropped() {
        for ending in [
            " discussing the feedback about performance and memory usage.",
            " discussing the feedback of the customer survey.",
            " discussing the results of the customer survey.",
            " discussing the customer survey.",
            " discussing the data.",
            " discussing the feedback.",
            " discussing",
        ] {
            let cut = format!("{HEARD}{ending}");
            let (heard, rest) = split_at_cut(&cut, WHOLE).unwrap();
            assert_eq!(heard, HEARD);
            assert_eq!(
                rest,
                "describing the remaining problems that we want to invent."
            );
        }
    }

    #[test]
    fn a_loop_is_dropped_with_the_ending() {
        let cut = format!(
            "{HEARD}{}",
            " discussing the feedback about performance and memory usage while also".repeat(20)
        );
        assert_eq!(split_at_cut(&cut, WHOLE).unwrap().0, HEARD);
    }

    #[test]
    fn the_first_words_after_the_cut_are_repaired() {
        let expected = "describing the remaining problems that we want to invent.";
        let tail = "the remaining problems that we want to investigate before the public release";
        let full = format!("describing {tail}");
        // As logged: heard well, and the cut word missing
        assert_eq!(repair_start(&full, expected), full);
        assert_eq!(repair_start(tail, expected), full);
        // Its second half taken for another word
        assert_eq!(repair_start(&format!("Scribing {tail}"), expected), full);
        // Heard on both sides of the cut
        assert_eq!(repair_start(&full, &expected["describing ".len()..]), tail);
        // Nothing to go by
        assert_eq!(repair_start("Thank you.", expected), "Thank you.");
        assert_eq!(repair_start(tail, ""), tail);
    }

    #[test]
    fn japanese_is_compared_by_character() {
        let whole = "次に長い話が続いた時に、最後の2行がきちんと読めるかを見て、それから静かになった後で一行に縮むかどうかを確認して";
        let (heard, rest) = split_at_cut(
            "次に長い話が続いた時に最後の2行がきちんと読めるかを見てそれから静かになった後でご視聴ありがとうございました。",
            whole,
        )
        .unwrap();
        assert_eq!(
            heard,
            "次に長い話が続いた時に最後の2行がきちんと読めるかを見てそれから静かになった後で"
        );
        assert_eq!(rest, "一行に縮むかどうかを確認して");
        assert_eq!(
            repair_start("5に縮むかどうかを確認して最後に途中で", rest),
            "一行に縮むかどうかを確認して最後に途中で"
        );
    }

    #[test]
    fn a_different_spelling_is_not_an_invented_ending() {
        let cut = "これはコトノハの字幕のテストです。来週の会議の予定を確認します。";
        let whole = "これは、ことの葉の字幕のテストです。来週の会議の予定を確認しますので";
        assert_eq!(split_at_cut(cut, whole).unwrap(), (cut, "ので"));
        let cut = "The activation rate improved by 12% and we don't expect a change.";
        let whole =
            "The activation rate improved by 12 percent and we don’t expect a change in the";
        assert_eq!(split_at_cut(cut, whole).unwrap().0, cut);
    }

    #[test]
    fn unrelated_texts_are_not_compared() {
        assert_eq!(
            split_at_cut("I'm going to go.", "Let's review the roadmap."),
            None
        );
        assert_eq!(split_at_cut("今日は説明します", ""), None);
        assert_eq!(split_at_cut("", "今日は説明します"), None);
        // Nothing heard in place of the ending
        assert_eq!(
            split_at_cut("今日は字幕の説明をします", "今日は字幕の説明"),
            None
        );
    }
}
