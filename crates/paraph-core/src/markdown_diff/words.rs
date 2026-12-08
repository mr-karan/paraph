use std::ops::Range;

use similar::DiffTag;
use unicode_segmentation::UnicodeSegmentation;

use super::{bounded_diff, DiffRanges};

struct Tokens<'a> {
    words: Vec<&'a str>,
    // Index of the first Unicode scalar of each token, plus the end of text.
    offsets: Vec<usize>,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Self {
        let mut words = Vec::new();
        let mut offsets = Vec::new();
        let mut byte = 0;
        let mut start = 0;
        let mut glyph = 0;
        let mut was_space = false;
        // Unicode word boundaries keep unspaced scripts useful. Within a word,
        // give punctuation its own token and keep combining marks and emoji intact.
        for segment in text.split_word_bounds() {
            let mut was_word = false;
            for cluster in segment.graphemes(true) {
                let first = cluster.chars().next().expect("nonempty grapheme");
                let word = first.is_alphanumeric();
                let space = first.is_whitespace();
                if !(word && was_word || space && was_space) {
                    if byte > start {
                        words.push(&text[start..byte]);
                    }
                    start = byte;
                    offsets.push(glyph);
                }
                byte += cluster.len();
                glyph += cluster.chars().count();
                was_word = word;
                was_space = space;
            }
        }
        if byte > start {
            words.push(&text[start..]);
        }
        offsets.push(glyph);
        Self { words, offsets }
    }

    fn glyphs(&self, tokens: &Range<usize>) -> Range<usize> {
        self.offsets[tokens.start]..self.offsets[tokens.end]
    }
}

pub(super) fn diff(
    old: &str,
    new: &str,
    pinned: &[bool],
    insertion_gaps: &[usize],
) -> Vec<DiffRanges> {
    let old = Tokens::new(old);
    let new = Tokens::new(new);
    let change_size =
        |(_, before, after): &DiffRanges| old.glyphs(before).len().max(new.glyphs(after).len());
    let mut ops = Vec::new();
    for mut change in bounded_diff(&old.words, &new.words) {
        while change.0 != DiffTag::Equal {
            let [.., left, (DiffTag::Equal, equal, _)] = ops.as_slice() else {
                break;
            };
            let (_, left_old, left_new) = left;
            let (_, right_old, right_new) = &change;
            let glyphs = old.glyphs(equal);
            // Fold at most a word and its surrounding spaces. Keep a longer
            // common phrase, a pinned glyph, or a separator between independent edits.
            if equal.len() > 3
                || glyphs.len() > change_size(left)
                || glyphs.len() > change_size(&change)
                || (left_old.is_empty() && right_old.is_empty())
                || (left_new.is_empty() && right_new.is_empty())
                || pinned[glyphs].contains(&true)
            {
                break;
            }
            // A fold places all replacement text at its far edge. Keep the edits
            // separate if that would move text past a pending insertion.
            let span = old.glyphs(&(left_old.start..right_old.end));
            let first_gap = insertion_gaps.partition_point(|&gap| gap < span.start);
            if insertion_gaps
                .get(first_gap)
                .is_some_and(|&gap| gap <= span.end)
            {
                break;
            }
            change = (
                DiffTag::Replace,
                left_old.start..right_old.end,
                left_new.start..right_new.end,
            );
            ops.truncate(ops.len() - 2);
        }
        ops.push(change);
    }
    ops.into_iter()
        .map(|(tag, before, after)| (tag, old.glyphs(&before), new.glyphs(&after)))
        .collect()
}
