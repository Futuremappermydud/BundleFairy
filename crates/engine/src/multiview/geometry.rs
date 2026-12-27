//! Linked GLES 3.1 AEP programs with a real geometry stage.
use super::*;

const GEOMETRY_REQUIREMENT: i64 = 0x1000;
pub(super) const GS_MASK: i64 = 0x08;

/// The upstream linker keys stages by their keywords. Don't let it select
/// a different hardware group or silently discard a conflicting program.
pub(super) fn validate_groups(vertices: &[Variant], stages: [&[Variant]; 4]) -> Result<()> {
    let Some(vertex) = vertices.first() else {
        return Err(Error::Unsupported(
            "missing geometry pass vertex program".into(),
        ));
    };
    for variants in stages {
        let mut keys = BTreeSet::new();
        for variant in variants {
            if variant.group != vertex.group || !keys.insert(&variant.keywords) {
                return Err(Error::Unsupported(
                    "ambiguous geometry pass variants".into(),
                ));
            }
        }
    }
    Ok(())
}

fn requirements(variant: &Variant) -> i64 {
    variant
        .parsed
        .get("m_ShaderRequirements")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

pub(super) fn require(
    parsed: &mut Value,
    vertex: &Variant,
    gs: &Variant,
    fragment: &Variant,
    patch: Option<(&Variant, &Variant)>,
) -> Result<()> {
    let mut required = requirements(vertex) | requirements(gs) | requirements(fragment);
    if let Some((h, d)) = patch {
        required |= requirements(h) | requirements(d) | PATCH_REQUIREMENTS;
    }
    if let Some(field) = parsed.get_mut("m_ShaderRequirements") {
        set_integer(field, required | GEOMETRY_REQUIREMENT)?;
    }
    Ok(())
}

pub(super) fn expand_tiers(records: &mut Records) -> Result<()> {
    // Player blobs split parameters from code. Direct3D's default
    // group is not one of the three Android hardware tiers.
    let mut tiers = Vec::new();
    let mut seen = BTreeMap::new();
    for (_, record, index, params) in std::mem::take(&mut records.player) {
        let key = keywords(&record)?.collect::<Vec<_>>();
        if let Some(previous) = seen.insert(key, (index, params)) {
            if previous != (index, params) {
                return Err(Error::Unsupported(
                    "conflicting geometry program tiers".into(),
                ));
            }
            continue;
        }
        for tier in 0..TIERS {
            let mut copy = record.clone();
            if let Some(field) = copy.get_mut("m_ShaderHardwareTier") {
                set_integer(field, tier)?;
            }
            tiers.push((tier as usize, copy, index, params));
        }
    }
    records.player = tiers;
    Ok(())
}
