//! The numbers that a pass gives to names.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::Value;

#[cfg(test)]
use super::{INSTANCED, SINGLE_PASS};

/// A pass's `m_NameIndices`, which gives every name in it a number.
pub struct Names {
    entries: Vec<(String, i32)>,
}

impl Names {
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn new(pass: &Value) -> Result<Self> {
        let malformed = || Error::Malformed("shader name table".into());
        let entries = pass
            .field("m_NameIndices")?
            .as_map()
            .ok_or_else(malformed)?
            .iter()
            .map(|(name, index)| {
                let index = index.as_i64().and_then(|index| i32::try_from(index).ok());
                Ok((
                    name.as_str().ok_or_else(malformed)?.to_owned(),
                    index.ok_or_else(malformed)?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self { entries })
    }

    pub fn name(&self, index: i32) -> Result<&str> {
        self.entries
            .iter()
            .find(|(_, known)| *known == index)
            .map(|(name, _)| name.as_str())
            .ok_or_else(|| Error::Malformed(format!("no shader name {index}")))
    }

    pub fn index(&mut self, name: &str) -> Result<i32> {
        if let Some((_, index)) = self.entries.iter().find(|(known, _)| known == name) {
            return Ok(*index);
        }
        let highest = self.entries.iter().map(|(_, index)| *index).max();
        let index = match highest {
            Some(index) => index
                .checked_add(1)
                .ok_or_else(|| Error::Unsupported("too many shader names".into()))?,
            None => 0,
        };
        self.entries.push((name.to_owned(), index));
        Ok(index)
    }

    /// Gives `new` the number that `old` had.
    #[allow(dead_code)]
    pub fn rename(&mut self, old: &str, new: &str) -> Result<i32> {
        if self.entries.iter().any(|(name, _)| name == new) {
            return Err(Error::Unsupported(format!("{new} is already in use")));
        }
        let entry = self.entries.iter_mut().find(|(name, _)| name == old);
        let (name, index) = entry.ok_or_else(|| Error::Malformed(format!("no name {old}")))?;
        *name = new.to_owned();
        Ok(*index)
    }

    /// Unity writes the table in name order.
    pub fn write(mut self, pass: &mut Value) -> Result<()> {
        self.entries.sort_unstable();
        let entries = self.entries.into_iter();
        *pass.field_mut("m_NameIndices")? = Value::Map(
            entries
                .map(|(name, index)| (Value::String(name.into_bytes()), Value::I32(index)))
                .collect(),
        );
        Ok(())
    }
}

pub fn name_index(pass: &Value, name: &str) -> Result<Option<i32>> {
    let index = pass.field("m_NameIndices")?.get(name);
    Ok(index
        .and_then(Value::as_i64)
        .and_then(|index| i32::try_from(index).ok()))
}

pub fn names_by_index(pass: &Value) -> Result<BTreeMap<i64, String>> {
    let names = pass.field("m_NameIndices")?.as_map().unwrap_or_default();
    names
        .iter()
        .map(|(name, index)| Some((index.as_i64()?, name.as_str()?.to_owned())))
        .collect::<Option<_>>()
        .ok_or_else(|| Error::Malformed("shader name table".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(fields: Vec<(&str, Value)>) -> Value {
        let fields = fields.into_iter();
        Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
    }

    fn text(text: &str) -> Value {
        Value::String(text.into())
    }

    fn pass(names: &[(&str, i32)]) -> Value {
        let names = names.iter();
        fields(vec![
            (
                "m_NameIndices",
                Value::Map(
                    names
                        .map(|(name, index)| (text(name), Value::I32(*index)))
                        .collect(),
                ),
            ),
            ("m_Type", Value::I32(0)),
        ])
    }

    #[test]
    fn renames_and_adds_names() {
        let mut value = pass(&[("A", 4), (SINGLE_PASS, 2)]);
        let mut names = Names::new(&value).unwrap();
        assert_eq!(names.rename(SINGLE_PASS, INSTANCED).unwrap(), 2);
        assert!(names.rename("A", INSTANCED).is_err());
        assert_eq!(names.index("A").unwrap(), 4);
        assert_eq!(names.index("UnityStereoGlobals").unwrap(), 5);
        names.write(&mut value).unwrap();
        assert_eq!(
            value,
            pass(&[("A", 4), (INSTANCED, 2), ("UnityStereoGlobals", 5)])
        );

        let mut full = Names::new(&pass(&[("Max", i32::MAX)])).unwrap();
        assert_eq!(full.index("Max").unwrap(), i32::MAX);
        assert!(matches!(full.index("Overflow"), Err(Error::Unsupported(_))));
    }
}
