//! Building event payloads as JSON.

use std::fmt::Write;
use uuid::Uuid;

/// One JSON object, built field by field. Text is escaped, so a value can never add
/// or change a field. PostgreSQL refuses text that contains a NUL character.
#[derive(Debug, Clone, Default)]
pub struct Payload {
    /// The fields between the braces.
    fields: String,
}

impl Payload {
    /// The object without fields.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(mut self, name: &str, value: &str) -> Self {
        self.name(name);
        push_text(&mut self.fields, value);
        self
    }

    /// Leaves the field out if there is no value.
    pub fn optional_text(self, name: &str, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.text(name, value),
            None => self,
        }
    }

    pub fn integer(self, name: &str, value: i64) -> Self {
        self.raw(name, &value.to_string())
    }

    pub fn id(self, name: &str, value: Uuid) -> Self {
        self.text(name, &value.to_string())
    }

    pub fn ids(self, name: &str, values: &[Uuid]) -> Self {
        let quoted: Vec<String> = values.iter().map(|id| format!("\"{id}\"")).collect();
        self.raw(name, &format!("[{}]", quoted.join(",")))
    }

    pub(crate) fn to_json(&self) -> String {
        format!("{{{}}}", self.fields)
    }

    fn raw(mut self, name: &str, json: &str) -> Self {
        self.name(name);
        self.fields.push_str(json);
        self
    }

    fn name(&mut self, name: &str) {
        if !self.fields.is_empty() {
            self.fields.push(',');
        }
        push_text(&mut self.fields, name);
        self.fields.push(':');
    }
}

/// Appends `value` as a JSON string (RFC 8259, section 7).
fn push_text(json: &mut String, value: &str) {
    json.push('"');
    for character in value.chars() {
        match character {
            '"' | '\\' => {
                json.push('\\');
                json.push(character);
            }
            '\0'..='\x1f' => {
                write!(json, "\\u{:04x}", u32::from(character)).expect("a String accepts writes");
            }
            _ => json.push(character),
        }
    }
    json.push('"');
}
