//! Choice snapshots shared by the interpreter, journal, mocks and terminal.
use crate::ast::Choice;
use crate::journal::{GateDecision, GateRequest};
use crate::json::Json;
use crate::report::json_string;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub items: Vec<Choice>,
    pub multiple: bool,
    pub custom: bool,
}

pub(crate) fn valid_id(id: &str) -> bool {
    crate::sexp::is_symbol_token(id) && !id.contains('.') && !id.contains(char::is_control)
}

pub(crate) fn validate(items: &[Choice], multiple: bool) -> Result<(), String> {
    if items.is_empty() {
        return Err("expected a nonempty array of choices".into());
    }
    let mut ids = HashSet::new();
    for item in items {
        if !valid_id(&item.id) {
            return Err(format!("invalid choice ID '{}'", item.id));
        }
        if !ids.insert(&item.id) {
            return Err(format!("duplicate choice ID '{}'", item.id));
        }
        if item.label.trim().is_empty()
            || item
                .description
                .as_ref()
                .is_some_and(|s| s.trim().is_empty())
        {
            return Err(format!(
                "choice '{}': label and description must not be blank",
                item.id
            ));
        }
    }
    if !multiple && items.iter().filter(|c| c.recommended).count() > 1 {
        return Err("only one recommendation is allowed for single selection".into());
    }
    Ok(())
}

fn parse_item(value: &Json) -> Result<Choice, String> {
    let Json::Object(fields) = value else {
        return Err("expected a choice object".into());
    };
    let mut seen = HashSet::new();
    for (key, _) in fields {
        if !matches!(key.as_str(), "id" | "label" | "description" | "recommended")
            || !seen.insert(key)
        {
            return Err(format!("unknown or duplicate choice field '{key}'"));
        }
    }
    let string = |key: &str| {
        value
            .get(key)
            .and_then(Json::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("expected string choice field '{key}'"))
    };
    Ok(Choice {
        id: string("id")?,
        label: string("label")?,
        description: value
            .get("description")
            .map(|_| string("description"))
            .transpose()?,
        recommended: match value.get("recommended") {
            None => false,
            Some(v) => v.as_bool().ok_or("expected boolean 'recommended'")?,
        },
    })
}

impl Options {
    pub(crate) fn from_array(value: &Json, multiple: bool, custom: bool) -> Result<Self, String> {
        let items = value
            .as_array()
            .ok_or("expected a JSON array of choices")?
            .iter()
            .map(parse_item)
            .collect::<Result<Vec<_>, _>>()?;
        validate(&items, multiple)?;
        Ok(Self {
            items,
            multiple,
            custom,
        })
    }
    pub(crate) fn parse(value: &Json) -> Result<Self, String> {
        let flag = |key: &str| {
            value
                .get(key)
                .and_then(Json::as_bool)
                .ok_or_else(|| format!("invalid choices flag '{key}'"))
        };
        let (multiple, custom) = (flag("multiple")?, flag("custom")?);
        let items = value.get("items").ok_or("missing choices.items")?;
        if custom && !multiple && items.as_array().is_some_and(|a| a.is_empty()) {
            return Ok(Self {
                items: vec![],
                multiple,
                custom,
            });
        }
        Self::from_array(items, multiple, custom)
    }
    pub fn json(&self) -> String {
        let items = self
            .items
            .iter()
            .map(|c| {
                let description = c
                    .description
                    .as_ref()
                    .map(|s| format!(r#","description":{}"#, json_string(s)))
                    .unwrap_or_default();
                format!(
                    r#"{{"id":{},"label":{},"recommended":{}{}}}"#,
                    json_string(&c.id),
                    json_string(&c.label),
                    c.recommended,
                    description
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{"items":[{}],"multiple":{},"custom":{}}}"#,
            items, self.multiple, self.custom
        )
    }
    pub fn preview(&self) -> String {
        let mut lines = vec![if self.multiple {
            "Select one or more:"
        } else if self.items.is_empty() {
            "Enter an answer:"
        } else {
            "Select one:"
        }
        .to_owned()];
        for c in &self.items {
            let star = if c.recommended {
                " ★ Recommended"
            } else {
                ""
            };
            lines.push(format!("  {}: {}{star}", c.id, c.label));
            if let Some(desc) = &c.description {
                lines.push(format!("    {desc}"));
            }
        }
        if self.custom {
            lines.push("  --custom TEXT".into());
        }
        lines.join("\n")
    }
}

#[test]
fn dynamic_choices_reject_invalid_entries_and_round_trip_metadata() {
    use crate::json::parse_json_line;
    for raw in [
        r#"{}"#,
        "[]",
        r#"[{"id":"a"}]"#,
        r#"[{"id":"a","label":"A","recommended":1}]"#,
        r#"[{"id":"a","label":"A","description":null}]"#,
        r#"[{"id":"a","label":"A","extra":true}]"#,
        r#"[{"id":"a","label":"A"},{"id":"a","label":"B"}]"#,
    ] {
        assert!(
            Options::from_array(&parse_json_line(raw).unwrap(), false, true).is_err(),
            "{raw}"
        );
    }
    let value = parse_json_line(
        r#"[{"id":"yes?","label":"Yes","description":"First\nsecond","recommended":true}]"#,
    )
    .unwrap();
    let options = Options::from_array(&value, false, true).unwrap();
    assert_eq!(
        Options::parse(&parse_json_line(&options.json()).unwrap()).unwrap(),
        options
    );
}

impl GateRequest {
    pub fn validate_answer(&self, decision: &GateDecision) -> Result<(), &'static str> {
        let count = decision.selected.len() + usize::from(decision.custom.is_some());
        let Some(options) = self
            .choices
            .as_ref()
            .filter(|_| decision.action == "approve")
        else {
            return if count == 0 {
                Ok(())
            } else {
                Err("selections and custom text require choice gate approval")
            };
        };
        if decision.comment.is_some() {
            return Err("choice approval takes selections or custom text instead of a comment");
        }
        if count == 0 {
            return Err("choice approval requires an answer");
        }
        if !options.multiple && count > 1 {
            return Err("this gate allows only one answer");
        }
        if let Some(s) = &decision.custom {
            if !options.custom {
                return Err("this gate does not allow custom answers");
            }
            if s.trim().is_empty() {
                return Err("custom answer must not be blank");
            }
        }
        let mut ids: HashSet<_> = decision.selected.iter().collect();
        if ids.len() != decision.selected.len() {
            return Err("duplicate choice ID");
        }
        for c in &options.items {
            ids.remove(&c.id);
        }
        if !ids.is_empty() {
            return Err("unknown choice ID");
        }
        Ok(())
    }
}
