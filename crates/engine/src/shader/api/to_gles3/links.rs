//! Which variants of the stages go into one program.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::Value;

use crate::shader::{api::without_shadows, object::*};

/// The most programs for one pass. The largest in the corpus has 64.
const MAX_LINKS: usize = 1 << 12;

/// The most comparisons to find them. That pass needs 200,000.
const MAX_COMPARISONS: usize = 1 << 24;

/// One program for Quest, which holds both stages.
pub(super) struct Link<'a, T> {
    pub(super) vertex: &'a T,
    pub(super) fragment: &'a T,
    /// The variant that Direct3D would use, which may have screen shadows.
    pub(super) donor: &'a T,
}

impl<'a, T> Link<'a, T> {
    /// The keywords of `donor` that the vertex variant lacks.
    pub(super) fn extra(&self, words: fn(&T) -> &[String]) -> Vec<&'a str> {
        let known: BTreeSet<_> = words(self.vertex).iter().collect();
        let extra = words(self.donor).iter().filter(|w| !known.contains(w));
        extra.map(String::as_str).collect()
    }
}

/// Pairs the variants of both stages.
///
/// Direct3D picks a variant for each stage by itself, so Unity leaves out the
/// keywords that a stage does not use. A Quest program holds both stages. So, as
/// Unity does there, this links each two variants that Direct3D would use
/// together for some keywords.
pub(super) fn links<'a, T>(
    vertices: &'a [T],
    fragments: &'a [T],
    words: fn(&T) -> &[String],
) -> Result<Vec<Link<'a, T>>> {
    let too_many = || Error::Unsupported("too many shader variants".into());
    let refuse = |stage, variant| {
        let keywords = words(variant).join(" ");
        Error::Unsupported(format!("no {stage} variant for [{keywords}]"))
    };
    let pairs = vertices.len().saturating_mul(fragments.len());
    if pairs.saturating_mul(vertices.len() + fragments.len()) > MAX_COMPARISONS {
        return Err(too_many());
    }
    // If two have the same keywords, the last one counts.
    let donors: BTreeMap<_, _> = fragments.iter().map(|item| (words(item), item)).collect();
    let mut lost: BTreeSet<_> = donors.keys().copied().collect();
    let mut links = Vec::new();
    for vertex in vertices {
        // In the order of the keywords that each adds.
        let mut found = BTreeMap::new();
        for (&keywords, &donor) in &donors {
            let both = words(vertex).iter().chain(keywords);
            let mut both: BTreeSet<_> = both.map(String::as_str).collect();
            if !is_used(vertex, &both, vertices, words) || !is_used(donor, &both, fragments, words)
            {
                continue;
            }
            lost.remove(keywords);
            let fragment = if both.remove(SCREEN_SHADOWS) {
                matching(&both, fragments, words)?
            } else {
                donor
            };
            let link = Link {
                vertex,
                fragment,
                donor,
            };
            found.insert(link.extra(words), link);
        }
        if found.is_empty() {
            return Err(refuse("fragment", vertex));
        }
        links.extend(found.into_values());
        if links.len() > MAX_LINKS {
            return Err(too_many());
        }
    }
    match lost.first().and_then(|keywords| donors.get(keywords)) {
        Some(fragment) => Err(refuse("vertex", fragment)),
        None => Ok(links),
    }
}

/// The geometry variant of each link, out of the vertex, fragment and geometry
/// variants.
///
/// Links are only made for what the vertex and fragment stages tell apart. If a
/// geometry stage tells more apart, something would be lost.
pub(super) fn geometry_variants<'a, T>(
    links: &[Link<T>],
    [vertices, fragments, geometries]: [&'a [T]; 3],
    words: fn(&T) -> &[String],
) -> Result<Vec<&'a T>> {
    let all = vertices.len() + fragments.len() + geometries.len();
    let pairs = links.len().saturating_mul(geometries.len());
    if pairs.saturating_mul(all) > MAX_COMPARISONS {
        return Err(Error::Unsupported("too many shader variants".into()));
    }
    let find = |link: &Link<T>| {
        let both = words(link.vertex).iter().chain(words(link.donor));
        let both: BTreeSet<_> = both.map(String::as_str).collect();
        let mut found = None;
        for geometry in geometries {
            let mut wanted = both.clone();
            wanted.extend(words(geometry).iter().map(String::as_str));
            if !is_used(geometry, &wanted, geometries, words)
                || !is_used(link.vertex, &wanted, vertices, words)
                || !is_used(link.donor, &wanted, fragments, words)
            {
                continue;
            }
            if wanted.len() > both.len() {
                return Err(Error::Unsupported(
                    "keywords that only geometry programs tell apart".into(),
                ));
            }
            found = Some(geometry);
        }
        found.ok_or_else(|| {
            let keywords: Vec<_> = both.iter().copied().collect();
            let keywords = keywords.join(" ");
            Error::Unsupported(format!("no geometry variant for [{keywords}]"))
        })
    };
    links.iter().map(find).collect()
}

/// Whether Direct3D would use this variant for `wanted`, which has all of its
/// keywords. That is not clear if another one fits just as well.
fn is_used<T>(
    variant: &T,
    wanted: &BTreeSet<&str>,
    variants: &[T],
    words: fn(&T) -> &[String],
) -> bool {
    let own = words(variant);
    variants.iter().map(words).all(|other| {
        other.len() < own.len()
            || other == own
            || !other.iter().all(|word| wanted.contains(word.as_str()))
    })
}

/// The variant of another stage that Direct3D would use with these keywords.
/// Some, such as `VERTEXLIGHT_ON`, only exist for vertex programs.
pub(super) fn matching<'a, T>(
    wanted: &BTreeSet<&str>,
    variants: &'a [T],
    words: fn(&T) -> &[String],
) -> Result<&'a T> {
    variants
        .iter()
        .filter(|variant| {
            let mut keywords = words(variant).iter();
            keywords.all(|keyword| wanted.contains(keyword.as_str()))
        })
        .max_by_key(|variant| words(variant).len())
        .ok_or_else(|| {
            let keywords: Vec<_> = wanted.iter().copied().collect();
            let keywords = keywords.join(" ");
            Error::Unsupported(format!("no fragment variant for [{keywords}]"))
        })
}

/// The variant itself, or the one like it without shadows from the main light.
pub(super) fn shadowless<'a>(variant: &'a Variant, variants: &'a [Variant]) -> Result<&'a Variant> {
    match variant.keywords.iter().any(|word| word == SCREEN_SHADOWS) {
        true => without_shadows(variant, variants),
        false => Ok(variant),
    }
}

/// Adds the ones of `donor` that are in `extra`.
pub(super) fn add_words(words: &mut Vec<String>, donor: &[String], extra: &[&str]) {
    let added = donor.iter().filter(|word| extra.contains(&word.as_str()));
    words.extend(added.cloned());
    words.sort_unstable();
}

/// Lists the keywords `extra` in a vertex record, as the fragment record `donor`
/// does.
pub(super) fn add_keywords(
    record: &mut Value,
    donor: &Value,
    extra: &[&str],
    (form, pass): (&Value, &Value),
) -> Result<()> {
    let mut words = variant_keywords(form, pass, donor)?.into_iter();
    for field in keyword_fields(donor) {
        let donor = donor.field(field)?.as_array().unwrap_or_default();
        let added = donor.iter().zip(words.by_ref());
        let added = added.filter(|(_, word)| extra.contains(&word.as_str()));
        let indices = array_mut(record.field_mut(field)?)?;
        indices.extend(added.map(|(index, _)| index.clone()));
        indices.sort_by_key(Value::as_u64);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Links variants given as keywords, and shows each program as
    /// `vertex+extra>fragment`.
    fn linked(vertices: &[&str], fragments: &[&str]) -> Result<Vec<String>> {
        let variants = |list: &[&str]| -> Vec<Vec<String>> {
            let words = |text: &&str| text.split_whitespace().map(str::to_owned).collect();
            list.iter().map(words).collect()
        };
        let (vertices, fragments) = (variants(vertices), variants(fragments));
        let links = links(&vertices, &fragments, Vec::as_slice)?;
        let show = |link: &Link<Vec<String>>| {
            let (vertex, fragment) = (link.vertex.join(" "), link.fragment.join(" "));
            format!(
                "{vertex}+{}>{fragment}",
                link.extra(Vec::as_slice).join(" ")
            )
        };
        Ok(links.iter().map(show).collect())
    }

    #[test]
    fn links_each_vertex_variant_with_its_fragment_variant() {
        let links = linked(&["", "A", "A V", "V"], &["", "A"]).unwrap();
        assert_eq!(links, ["+>", "A+>A", "A V+>A", "V+>"]);
        let error = linked(&["A", "B"], &["A"]).unwrap_err().to_string();
        assert!(error.contains("no fragment variant for [B]"), "{error}");
    }

    /// Unity gives Quest a program for each of these too. On PC it leaves the
    /// keyword out of the vertex stage, as in `Particles/Standard Unlit`.
    #[test]
    fn links_keywords_that_only_the_fragment_stage_has() {
        let links = linked(&["", "A"], &["", "F", "A", "A F"]).unwrap();
        assert_eq!(links, ["+>", "+F>F", "A+>A", "A+F>A F"]);
        // One of the two is always on.
        assert_eq!(linked(&[""], &["F", "G"]).unwrap(), ["+F>F", "+G>G"]);
        // `F` does nothing without `A`, so it needs no program there.
        let links = linked(&["", "A"], &["", "A F"]).unwrap();
        assert_eq!(links, ["+>", "A+>", "A+F>A F"]);
    }

    #[test]
    fn no_fragment_variant_is_lost() {
        // The vertex stage only tells `A` and `B` apart from the rest together.
        let links = linked(&["", "A B"], &["", "A", "B", "A B"]).unwrap();
        assert_eq!(links, ["+>", "+A>A", "+B>B", "A B+>A B"]);
        // Two vertex variants fit `A B` equally well, so it is not clear which
        // one Direct3D would use.
        let error = linked(&["", "A", "B"], &["", "A", "B", "A B"]);
        let error = error.unwrap_err().to_string();
        assert!(error.contains("no vertex variant for [A B]"), "{error}");
    }

    #[test]
    fn refuses_too_many_combinations_before_making_them() {
        // Unity's largest pass in the corpus has 64 by 32.
        let words = |count: usize| (0..count).map(|n| format!("K{n}")).collect::<Vec<_>>();
        let (vertices, fragments) = (words(300), words(300));
        let list = |words: &'static [String]| words.iter().map(String::as_str).collect::<Vec<_>>();
        let error = linked(&list(vertices.leak()), &list(fragments.leak()));
        let error = error.unwrap_err().to_string();
        assert!(error.contains("too many shader variants"), "{error}");
    }

    #[test]
    fn records_extra_keywords_as_the_fragment_variant_has_them() {
        let indices = |list: &[u16]| Value::Array(list.iter().copied().map(Value::U16).collect());
        let names = [("A", 1), ("F", 5), ("G", 6)];
        let names = names.map(|(name, index)| (Value::String(name.into()), Value::I32(index)));
        let pass = fields(vec![("m_NameIndices", Value::Map(names.into()))]);
        let record = |global: &[u16], local: &[u16]| {
            fields(vec![
                ("m_GlobalKeywordIndices", indices(global)),
                (LOCAL_KEYWORDS, indices(local)),
            ])
        };
        let mut found = record(&[1], &[]);
        let form = Value::Array(Vec::new());
        add_keywords(&mut found, &record(&[1], &[5, 6]), &["F"], (&form, &pass)).unwrap();
        assert_eq!(found, record(&[1], &[5]));

        // Unity 2021 numbers them for the whole shader and has one list.
        let words = ["F", "A", "G"].map(|word| Value::String(word.into()));
        let form = fields(vec![("m_KeywordNames", Value::Array(words.into()))]);
        let record = |list: &[u16]| fields(vec![("m_KeywordIndices", indices(list))]);
        let mut found = record(&[1]);
        add_keywords(&mut found, &record(&[0, 1, 2]), &["F"], (&form, &pass)).unwrap();
        assert_eq!(found, record(&[0, 1]));
    }

    #[test]
    fn leaves_out_screen_shadows() {
        let shadows = format!("A {SCREEN_SHADOWS}");
        let links = linked(&["A", &shadows], &["A", &shadows]).unwrap();
        assert_eq!(links, ["A+>A", &format!("{shadows}+>A")]);
        let links = linked(&["A"], &["A", &shadows]).unwrap();
        assert_eq!(links, ["A+>A", &format!("A+{SCREEN_SHADOWS}>A")]);
    }
}
