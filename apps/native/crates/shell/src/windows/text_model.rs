//! The editing model behind the Windows text field and the canvas text
//! input: value, selection/caret as grapheme-safe byte offsets, a marked
//! (IME composition) range, coalesced typing undo/redo and word moves.
//! No GPUI or Win32, so unit tests exercise it directly.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// One reversible change to the text, with the selection before and after
/// it so undo also restores where the caret stood.
#[derive(Clone, Debug)]
struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: (usize, usize),
    after: (usize, usize),
}

/// Whether a number field's committed text parses (AppKit validates only on
/// commit; intermediate IME/typing strings stay untouched).
pub fn valid_number(value: &str) -> bool {
    value.trim().parse::<f64>().is_ok_and(f64::is_finite)
}

/// A UTF-8 byte offset as a UTF-16 code-unit offset (AppKit's ranges).
pub fn utf8_to_utf16(text: &str, offset: usize) -> usize {
    text.char_indices()
        .take_while(|(i, _)| *i < offset)
        .map(|(_, c)| c.len_utf16())
        .sum()
}

/// A UTF-16 code-unit offset as a UTF-8 byte offset; inside a surrogate
/// pair it snaps to the character's end.
pub fn utf16_to_utf8(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units >= offset {
            return i;
        }
        units += c.len_utf16();
    }
    text.len()
}

#[derive(Default)]
pub struct TextModel {
    text: String,
    /// The selection's fixed end.
    anchor: usize,
    /// The selection's moving end; the caret stands here.
    cursor: usize,
    /// An input method's composing range, while it owns it.
    marked: Option<Range<usize>>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Consecutive inserts keep joining one undo step until a non-typing
    /// change (a move, a delete, a host value) splits the run.
    typing: bool,
    /// Column the last Up/Down kept, so jagged lines don't drift the caret.
    goal_column: Option<usize>,
}

impl TextModel {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Default::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The selected range, start before end.
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    /// (anchor, cursor): which way the selection runs.
    pub fn selection_ends(&self) -> (usize, usize) {
        (self.anchor, self.cursor)
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// Snap a byte offset to a grapheme boundary inside the text.
    fn snap(&self, offset: usize) -> usize {
        let offset = offset.min(self.text.len());
        if self.text.is_char_boundary(offset) {
            return offset;
        }
        self.text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .take_while(|i| *i < offset)
            .last()
            .unwrap_or(0)
    }

    pub fn set_cursor(&mut self, offset: usize) {
        let offset = self.snap(offset);
        self.anchor = offset;
        self.cursor = offset;
        self.goal_column = None;
    }

    /// `end == usize::MAX` selects to the text's end (AppKit's convention in
    /// `begin_editing_selecting_all`).
    pub fn set_selection(&mut self, anchor: usize, cursor: usize) {
        self.anchor = self.snap(anchor.min(self.text.len()));
        self.cursor = self.snap(if cursor == usize::MAX {
            self.text.len()
        } else {
            cursor.min(self.text.len())
        });
        self.goal_column = None;
    }

    pub fn select_all(&mut self) {
        self.set_selection(0, self.text.len());
    }

    /// The core change: replace `range` with `text`, record the undo step,
    /// and put the caret after what was inserted.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let start = range.start.min(range.end).min(self.text.len());
        let end = range.end.min(self.text.len());
        self.marked = None;
        let removed = self.text[start..end].to_owned();
        if removed.is_empty() && text.is_empty() {
            return;
        }
        let edit = Edit {
            start,
            removed,
            inserted: text.to_owned(),
            before: self.selection_ends(),
            after: (start + text.len(), start + text.len()),
        };
        self.text.replace_range(start..end, text);
        self.anchor = edit.after.0;
        self.cursor = edit.after.1;
        self.goal_column = None;
        if self.typing
            && edit.removed.is_empty()
            && self
                .undo
                .last()
                .is_some_and(|last| last.start + last.inserted.len() == edit.start)
        {
            // Typing runs on: the previous insert grows instead of stacking.
            let last = self.undo.last_mut().unwrap();
            last.inserted.push_str(text);
            last.after = edit.after;
        } else {
            self.typing = edit.removed.is_empty() && !text.is_empty();
            self.undo.push(edit);
        }
        self.redo.clear();
    }

    /// Typed text, from the IME or a key: replaces the marked range when the
    /// input method owns one, else the selection.
    pub fn insert(&mut self, text: &str) {
        let range = self.marked.clone().unwrap_or_else(|| self.selection());
        self.replace(range, text);
    }

    /// The IME's composing text: replaces the marked (or selected) range and
    /// stays marked until [`Self::unmark`]. Marked edits join the typing run
    /// so committing or replacing them stays one undo.
    pub fn set_marked(&mut self, text: &str) {
        let range = self.marked.clone().unwrap_or_else(|| self.selection());
        let start = range.start;
        let removed = self.text[start..range.end.min(self.text.len())].to_owned();
        self.text
            .replace_range(start..range.end.min(self.text.len()), text);
        if !removed.is_empty() || !text.is_empty() {
            self.undo.push(Edit {
                start,
                removed,
                inserted: text.to_owned(),
                before: self.selection_ends(),
                after: (start + text.len(), start + text.len()),
            });
            self.typing = false;
            self.redo.clear();
        }
        self.anchor = start + text.len();
        self.cursor = self.anchor;
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
    }

    /// The composition commits: the text stays, the mark lifts.
    pub fn unmark(&mut self) {
        self.marked = None;
    }

    fn prev_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .take_while(|i| *i < offset)
            .last()
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .map(|(i, g)| i + g.len())
            .find(|i| *i > offset)
            .unwrap_or(self.text.len())
    }

    /// The previous/next word boundary (unicode-segmentation's rules). Left
    /// lands on the previous word's start, skipping the whitespace between
    /// (AppKit's `moveWordLeft`); right lands on the next word's end.
    fn prev_word(&self, offset: usize) -> usize {
        self.text
            .split_word_bound_indices()
            .take_while(|(i, _)| *i < offset)
            .filter(|(_, w)| w.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_'))
            .map(|(i, _)| i)
            .last()
            .unwrap_or(0)
    }

    fn next_word(&self, offset: usize) -> usize {
        self.text
            .split_word_bound_indices()
            .map(|(i, w)| i + w.len())
            .find(|i| *i > offset)
            .unwrap_or(self.text.len())
    }

    /// Move the cursor; `extend` keeps the anchor (Shift).
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = self.snap(offset.min(self.text.len()));
        if !extend {
            self.anchor = offset;
        }
        self.cursor = offset;
        self.goal_column = None;
        self.typing = false;
    }

    /// Collapse to a selection edge first, as field editors do.
    fn collapse_or(&self, left: bool) -> Option<usize> {
        let s = self.selection();
        (s.start != s.end).then(|| if left { s.start } else { s.end })
    }

    pub fn move_left(&mut self, word: bool, extend: bool) {
        let to = if !extend {
            self.collapse_or(true)
        } else {
            None
        }
        .unwrap_or_else(|| {
            if word {
                self.prev_word(self.cursor)
            } else {
                self.prev_boundary(self.cursor)
            }
        });
        self.move_to(to, extend);
    }

    pub fn move_right(&mut self, word: bool, extend: bool) {
        let to = if !extend {
            self.collapse_or(false)
        } else {
            None
        }
        .unwrap_or_else(|| {
            if word {
                self.next_word(self.cursor)
            } else {
                self.next_boundary(self.cursor)
            }
        });
        self.move_to(to, extend);
    }

    /// Byte offset of the start of the line `offset` sits on.
    fn line_start(&self, offset: usize) -> usize {
        self.text[..offset]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    fn line_end(&self, offset: usize) -> usize {
        self.text[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(self.text.len())
    }

    /// Column of `offset` inside its line, in graphemes.
    fn column(&self, offset: usize) -> usize {
        self.text[self.line_start(offset)..offset]
            .graphemes(true)
            .count()
    }

    /// The byte offset `column` graphemes into `line`'s start.
    fn at_column(&self, line_start: usize, column: usize) -> usize {
        let end = self.line_end(line_start);
        self.text[line_start..end]
            .grapheme_indices(true)
            .nth(column)
            .map(|(i, _)| line_start + i)
            .unwrap_or(end)
    }

    pub fn move_home(&mut self, extend: bool) {
        self.move_to(self.line_start(self.cursor), extend);
    }

    pub fn move_end(&mut self, extend: bool) {
        self.move_to(self.line_end(self.cursor), extend);
    }

    /// Up/Down by whole lines (a multiline field), keeping the column.
    pub fn move_line(&mut self, down: bool, extend: bool) {
        let column = self
            .goal_column
            .unwrap_or_else(|| self.column(self.cursor));
        let start = self.line_start(self.cursor);
        let to = if down {
            let next = self.line_end(self.cursor) + 1;
            (next <= self.text.len()).then(|| self.at_column(next, column))
        } else {
            (start > 0).then(|| {
                let prev_end = start - 1;
                self.at_column(self.line_start(prev_end), column)
            })
        };
        if let Some(to) = to {
            if !extend {
                self.anchor = to;
            }
            self.cursor = to;
            self.goal_column = Some(column);
            self.typing = false;
        }
    }

    pub fn delete_backward(&mut self, word: bool) {
        let s = self.selection();
        if s.start != s.end {
            self.replace(s, "");
            self.typing = false;
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let start = if word {
            self.prev_word(self.cursor)
        } else {
            self.prev_boundary(self.cursor)
        };
        self.replace(start..self.cursor, "");
        self.typing = false;
    }

    pub fn delete_forward(&mut self, word: bool) {
        let s = self.selection();
        if s.start != s.end {
            self.replace(s, "");
            self.typing = false;
            return;
        }
        if self.cursor == self.text.len() {
            return;
        }
        let end = if word {
            self.next_word(self.cursor)
        } else {
            self.next_boundary(self.cursor)
        };
        self.replace(self.cursor..end, "");
        self.typing = false;
    }

    /// A host value: replaces everything, drops the undo that named text it
    /// no longer holds (PM-749), and selects nothing.
    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_owned();
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.typing = false;
        self.anchor = self.snap(self.cursor.min(self.text.len()));
        self.cursor = self.anchor;
    }

    /// An outside change while editing (undo on canvas, the inspector):
    /// keeps the selection where it still fits; a composition is never
    /// interrupted (the caller checks first).
    pub fn replace_text(&mut self, text: &str) {
        let s = self.selection();
        self.set_text(text);
        self.set_selection(s.start.min(self.text.len()), s.end.min(self.text.len()));
    }

    pub fn undo(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else {
            return false;
        };
        self.text
            .replace_range(edit.start..edit.start + edit.inserted.len(), &edit.removed);
        self.anchor = edit.before.0;
        self.cursor = edit.before.1;
        self.marked = None;
        self.typing = false;
        self.redo.push(edit);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else {
            return false;
        };
        self.text
            .replace_range(edit.start..edit.start + edit.removed.len(), &edit.inserted);
        self.anchor = edit.after.0;
        self.cursor = edit.after.1;
        self.marked = None;
        self.typing = false;
        self.undo.push(edit);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_at_caret_and_over_selection() {
        let mut m = TextModel::new("hello");
        m.set_cursor(5);
        m.insert("!");
        assert_eq!(m.text(), "hello!");
        assert_eq!(m.selection(), 6..6);
        m.set_selection(0, 5);
        m.insert("bye");
        assert_eq!(m.text(), "bye!");
    }

    #[test]
    fn caret_moves_are_grapheme_safe() {
        let mut m = TextModel::new("a\u{0301}bc"); // á as a + combining accent
        m.set_cursor(m.text().len());
        m.move_left(false, false);
        assert_eq!(m.selection(), 4..4, "past 'c'");
        m.move_left(false, false);
        assert_eq!(m.selection(), 3..3, "past 'b'");
        m.move_left(false, false);
        assert_eq!(m.selection(), 0..0, "the whole grapheme, never inside it");
    }

    #[test]
    fn word_moves_and_deletes() {
        let mut m = TextModel::new("one two  three");
        m.set_cursor(14);
        m.move_left(true, false);
        assert_eq!(m.selection(), 9..9, "Ctrl-Left to 'three'");
        m.move_left(true, true);
        assert_eq!(m.selection(), 4..9, "Shift selects back over the gap");
        m.set_cursor(14);
        m.delete_backward(true);
        assert_eq!(m.text(), "one two  ");
    }

    #[test]
    fn typing_undo_coalesces_but_deletes_split() {
        let mut m = TextModel::new("");
        m.insert("hel");
        m.insert("lo");
        assert!(m.undo());
        assert_eq!(m.text(), "", "one undo takes the whole typed run");
        assert!(m.redo());
        m.delete_backward(false);
        m.insert("p");
        assert!(m.undo());
        assert_eq!(m.text(), "hell", "the delete split the run");
    }

    #[test]
    fn marked_text_replaces_then_commits() {
        let mut m = TextModel::new("abc");
        m.set_cursor(3);
        m.set_marked("d");
        assert_eq!(m.text(), "abcd");
        assert_eq!(m.marked(), Some(3..4));
        m.set_marked("de");
        assert_eq!(m.text(), "abcde");
        assert_eq!(m.marked(), Some(3..5));
        m.unmark();
        assert_eq!(m.marked(), None);
        m.insert("f");
        assert_eq!(m.text(), "abcdef");
    }

    #[test]
    fn marked_replacement_over_selection() {
        let mut m = TextModel::new("hello");
        m.set_selection(0, 5);
        m.set_marked("n");
        assert_eq!(m.text(), "n");
        assert_eq!(m.marked(), Some(0..1));
    }

    #[test]
    fn lines_and_columns() {
        let mut m = TextModel::new("ab\ncdef\nx");
        m.set_cursor(7); // 'f' on line 2, column 3
        m.move_home(false);
        assert_eq!(m.selection(), 3..3);
        m.move_end(false);
        assert_eq!(m.selection(), 7..7);
        m.move_line(true, false);
        assert_eq!(m.selection(), 9..9, "clamped to the short line's end");
        m.set_cursor(7);
        m.move_line(true, false);
        assert_eq!(m.selection(), 9..9);
        m.move_line(false, false);
        assert_eq!(m.selection(), 7..7, "the kept column returns");
    }

    #[test]
    fn utf16_roundtrip() {
        let text = "a\u{1f600}b";
        assert_eq!(utf8_to_utf16(text, 1), 1);
        assert_eq!(utf8_to_utf16(text, 5), 3);
        assert_eq!(utf16_to_utf8(text, 3), 5);
        assert_eq!(utf16_to_utf8(text, 4), 6);
    }

    #[test]
    fn number_validation() {
        assert!(valid_number(" 30 "));
        assert!(valid_number("-1.5e3"));
        assert!(!valid_number("30fps"));
        assert!(!valid_number(""));
        assert!(!valid_number("NaNabc"));
    }

    #[test]
    fn undo_restores_selection() {
        let mut m = TextModel::new("abc");
        m.set_selection(0, 2);
        m.insert("X");
        assert!(m.undo());
        assert_eq!(m.text(), "abc");
        assert_eq!(m.selection(), 0..2);
    }
}
