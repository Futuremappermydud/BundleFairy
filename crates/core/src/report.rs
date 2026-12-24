use serde::Serialize;

/// How closely an output object matches its source. Ordered best to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fidelity {
    /// Carried over unchanged, or re-encoded without loss.
    Exact,
    /// Translated or re-encoded; expected to look the same.
    Translated,
    /// Replaced by a hand-made equivalent of the same shader.
    Replaced,
    /// Replaced by a generic stand-in. Expect visible differences.
    Fallback,
    /// Could not be carried over.
    Dropped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportEntry {
    /// Object kind, such as `shader` or `texture`.
    pub kind: String,
    pub name: String,
    pub fidelity: Fidelity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What happened to each object in a conversion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub translator_revision: u32,
    pub target: &'static str,
    pub entries: Vec<ReportEntry>,
}

impl Report {
    pub fn new(target: &'static str) -> Self {
        Self {
            translator_revision: crate::TRANSLATOR_REVISION,
            target,
            entries: Vec::new(),
        }
    }

    /// The worst fidelity of any object: the headline a user should see.
    pub fn overall(&self) -> Fidelity {
        self.entries
            .iter()
            .map(|entry| entry.fidelity)
            .max()
            .unwrap_or(Fidelity::Exact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_is_the_worst_entry() {
        let mut report = Report::new("pc-birp-spi");
        assert_eq!(report.overall(), Fidelity::Exact);
        for fidelity in [Fidelity::Translated, Fidelity::Fallback, Fidelity::Exact] {
            report.entries.push(ReportEntry {
                kind: "shader".into(),
                name: "Test".into(),
                fidelity,
                note: None,
            });
        }
        assert_eq!(report.overall(), Fidelity::Fallback);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["entries"][1]["fidelity"], "fallback");
    }
}
