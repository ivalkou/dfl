use super::{console, edit_line, input_line, Key};
use dfl::choices::Options;

pub(super) struct Choices<'a> {
    options: &'a Options,
    focus: usize,
    checked: Vec<bool>,
    custom: Option<String>,
    draft: Option<String>,
    cursor: usize,
}

impl<'a> Choices<'a> {
    pub fn new(options: &'a Options) -> Self {
        let focus = options
            .items
            .iter()
            .position(|item| item.recommended)
            .unwrap_or(0);
        Self {
            options,
            focus,
            checked: options.items.iter().map(|item| item.recommended).collect(),
            custom: None,
            draft: (options.items.is_empty() && options.custom).then(String::new),
            cursor: 0,
        }
    }

    pub fn editing(&self) -> bool {
        self.draft.is_some()
    }

    fn other(&self) -> bool {
        self.options.custom && self.focus == self.options.items.len()
    }

    fn count(&self) -> usize {
        self.options.items.len() + usize::from(self.options.custom)
    }

    pub fn navigate(&mut self, down: bool) {
        let count = self.count().max(1);
        self.focus = (self.focus + if down { 1 } else { count - 1 }) % count;
    }

    fn start_edit(&mut self) {
        let text = self.custom.clone().unwrap_or_default();
        self.cursor = text.len();
        self.draft = Some(text);
    }

    pub fn toggle(&mut self) {
        if self.other() {
            if self.options.multiple && self.custom.is_some() {
                self.custom = None;
            } else {
                self.start_edit();
            }
        } else if self.options.multiple {
            if let Some(selected) = self.checked.get_mut(self.focus) {
                *selected = !*selected;
            }
        }
    }

    // Keep pasted line breaks in the draft; only the list can approve a gate.
    pub fn edit(&mut self, key: Key, notice: &mut String) {
        let Some(text) = &mut self.draft else { return };
        notice.clear();
        match key {
            Key::Esc => self.draft = None,
            Key::Char('\t') if text.trim().is_empty() => {
                *notice = "An answer is required.".into();
            }
            Key::Char('\t') => self.custom = self.draft.take(),
            Key::Enter => {
                text.insert(self.cursor, '\n');
                self.cursor += 1;
            }
            _ => edit_line(text, &mut self.cursor, &key),
        }
    }

    pub fn confirm(&mut self, notice: &mut String) -> Option<(Vec<String>, Option<String>)> {
        let selected: Vec<_> = self
            .options
            .items
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                if self.options.multiple {
                    self.checked[*i]
                } else {
                    *i == self.focus
                }
            })
            .map(|(_, item)| item.id.clone())
            .collect();
        let custom = if self.options.multiple || self.other() {
            self.custom.clone()
        } else {
            None
        };
        if selected.is_empty() && custom.is_none() {
            if self.other() {
                self.start_edit();
            } else {
                *notice = "Select at least one answer.".into();
            }
            return None;
        }
        Some((selected, custom))
    }

    pub fn hints(&self) -> &'static str {
        if self.options.multiple {
            "[↑/↓] Choose  [Space] Toggle"
        } else if self.options.items.is_empty() {
            "[Space] Edit answer"
        } else if self.other() {
            "[↑/↓] Choose  [Space] Edit Other"
        } else {
            "[↑/↓] Choose"
        }
    }

    pub fn lines(&self, height: usize, width: usize) -> Vec<String> {
        if let Some(text) = &self.draft {
            let before = &text[..self.cursor];
            let line = before.matches('\n').count();
            let col = before.rsplit('\n').next().unwrap().len();
            let first = line.saturating_sub(height / 2);
            return text
                .split('\n')
                .enumerate()
                .skip(first)
                .take(height)
                .map(|(i, row)| {
                    if i == line {
                        format!(
                            " {} {}",
                            console::cyan("❯"),
                            input_line(row, col, width.saturating_sub(3))
                        )
                    } else {
                        format!("   {row}")
                    }
                })
                .collect();
        }
        let description = self
            .options
            .items
            .get(self.focus)
            .and_then(|item| item.description.as_deref());
        let details = description
            .filter(|_| height > 1)
            .map(|text| {
                console::wrap_visible_line(
                    &console::diagnostic_text(text),
                    width.saturating_sub(3).max(1),
                )
            })
            .unwrap_or_default();
        let rows = height.saturating_sub(details.len().min(height.saturating_sub(1)));
        let start = self
            .focus
            .saturating_sub(rows / 2)
            .min(self.count().saturating_sub(rows));
        let mut lines = Vec::new();
        for i in (start..self.count()).take(rows) {
            let mut row = if i == self.focus { " ❯ " } else { "   " }.to_owned();
            if self.options.multiple {
                let selected = self
                    .checked
                    .get(i)
                    .copied()
                    .unwrap_or(self.custom.is_some());
                row.push_str(if selected { "[x] " } else { "[ ] " });
            }
            if let Some(item) = self.options.items.get(i) {
                row.push_str(&console::diagnostic_text(&item.label));
                row.push_str(&format!(" [{}]", console::diagnostic_text(&item.id)));
                if item.recommended {
                    row.push_str(&console::yellow("  ★ Recommended"));
                }
            } else {
                row.push_str("Other");
                if let Some(text) = &self.custom {
                    row.push_str(": ");
                    row.push_str(&text.replace('\n', " ↵ "));
                }
            }
            lines.push(row);
        }
        for text in details.iter().take(height.saturating_sub(lines.len())) {
            lines.push(format!("   {}", console::dim(text)));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dfl::ast::Choice;

    fn options(multiple: bool, custom: bool) -> Options {
        Options {
            items: ["a", "b", "c"]
                .into_iter()
                .map(|id| Choice {
                    id: id.into(),
                    label: format!("Item {id}"),
                    description: Some(format!("Details {id}")),
                    recommended: id == "b",
                })
                .collect(),
            multiple,
            custom,
        }
    }

    #[test]
    fn choices_replace_only_approval_and_keep_review_actions_accessible() {
        use super::super::{review::Review, GateRequest};
        let mut request = GateRequest {
            addr: String::new(),
            request_id: "req".into(),
            name: "review".into(),
            round: 1,
            instructions: "Which?".into(),
            reads: vec![],
            writes: vec![],
            allow_revise: true,
            revision: String::new(),
            choices: None,
        };
        let ordinary = Review::new(&request, "flow", "run", "Direct")
            .lines(24, 80)
            .join("\n");
        assert!(ordinary.contains("[a] Approve step") && !ordinary.contains("[Enter] Confirm"));
        let mut options = options(true, true);
        options.items[0].label = "\x1b[2J\n".into();
        request.choices = Some(options);
        let mut review = Review::new(&request, "flow", "run", "Direct");
        let text = review.lines(24, 80).join("\n");
        for hint in [
            "Which?",
            "[Enter] Confirm",
            "[Space] Toggle",
            "[c] Request changes",
            "[r] Reject",
            "[3] Changes",
            "[4] Artifacts",
            "[x] Item b",
            "Other",
        ] {
            assert!(text.contains(hint), "{text}");
        }
        assert!(!text.contains("[a] Approve") && !text.contains("\x1b[2J"));
        for h in 0..15 {
            for w in [0, 1, 25, 80] {
                let lines = review.lines(h, w);
                assert!(
                    lines.len() <= h
                        && lines
                            .iter()
                            .all(|l| !l.contains('\n') && console::visible_width(l) <= w)
                );
            }
        }
        review.action = Some("revise");
        let text = review.lines(24, 80).join("\n");
        assert!(text.contains("Review comment:") && !text.contains("[Enter] Confirm"));
    }

    #[test]
    fn single_defaults_to_recommended_or_first_and_tracks_focus() {
        let mut options = options(false, false);
        let mut choices = Choices::new(&options);
        let mut notice = String::new();
        let text = choices.lines(4, 80).join("\n");
        assert!(
            text.contains("❯ Item b")
                && text.contains("★ Recommended")
                && text.contains("Details b")
        );
        assert_eq!(choices.confirm(&mut notice).unwrap().0, ["b"]);
        choices.navigate(false);
        choices.navigate(false);
        assert!(choices.lines(1, 80)[0].contains("❯ Item c"));
        assert_eq!(choices.confirm(&mut notice).unwrap().0, ["c"]);
        options.items[1].recommended = false;
        assert_eq!(
            Choices::new(&options).confirm(&mut notice).unwrap().0,
            ["a"]
        );
    }

    #[test]
    fn multiple_forbids_empty_and_returns_declaration_order_with_optional_text() {
        let mut options = options(true, true);
        options.items[2].recommended = true;
        let mut choices = Choices::new(&options);
        let mut notice = String::new();
        assert_eq!(choices.confirm(&mut notice).unwrap().0, ["b", "c"]);
        choices.toggle();
        choices.navigate(true);
        choices.toggle();
        assert!(choices.confirm(&mut notice).is_none());
        assert!(!notice.is_empty());
        choices.toggle();
        choices.navigate(true);
        choices.toggle();
        choices.edit(Key::Char('я'), &mut notice);
        choices.edit(Key::Char('\t'), &mut notice);
        choices.navigate(true);
        choices.toggle();
        assert_eq!(
            choices.confirm(&mut notice),
            Some((vec!["a".into(), "c".into()], Some("я".into())))
        );
        choices.navigate(false);
        choices.toggle();
        assert_eq!(choices.confirm(&mut notice).unwrap().1, None);
    }

    #[test]
    fn other_is_exclusive_in_single_mode_and_cancel_preserves_saved_answer() {
        let options = options(false, true);
        let mut choices = Choices::new(&options);
        let mut notice = String::new();
        choices.navigate(true);
        choices.navigate(true);
        assert!(choices.confirm(&mut notice).is_none());
        assert!(choices.editing());
        choices.edit(Key::Char('x'), &mut notice);
        choices.edit(Key::Char('\t'), &mut notice);
        choices.toggle();
        choices.edit(Key::Char('y'), &mut notice);
        choices.edit(Key::Esc, &mut notice);
        assert_eq!(
            choices.confirm(&mut notice),
            Some((vec![], Some("x".into())))
        );
        choices.navigate(true);
        assert_eq!(choices.confirm(&mut notice), Some((vec!["a".into()], None)));
    }

    #[test]
    fn text_only_starts_editing_and_preserves_multiline_command_characters() {
        let mut options = options(false, true);
        options.items.clear();
        let mut choices = Choices::new(&options);
        let mut notice = String::new();
        assert!(choices.editing());
        choices.edit(Key::Enter, &mut notice);
        choices.edit(Key::Char('\t'), &mut notice);
        assert!(choices.editing() && !notice.is_empty());
        choices.edit(Key::Backspace, &mut notice);
        for key in [
            Key::Char('ф'),
            Key::Enter,
            Key::Char('r'),
            Key::Left,
            Key::Char('к'),
        ] {
            choices.edit(key, &mut notice);
        }
        assert!(choices.lines(1, 80)[0].contains("к│r"));
        choices.edit(Key::Char('\t'), &mut notice);
        assert!(!choices.editing());
        assert_eq!(
            choices.confirm(&mut notice),
            Some((vec![], Some("ф\nкr".into())))
        );
    }
}
