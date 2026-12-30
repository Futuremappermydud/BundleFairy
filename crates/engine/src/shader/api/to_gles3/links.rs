//! Which variants of the stages go into one program.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
};

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::Value;

use crate::shader::{api::without_shadows, object::*};

/// The most programs for one pass.
const MAX_LINKS: usize = 1 << 12;

/// The most work to find them, in 64-bit words compared. `Uber` of Unity's
/// post-processing package needs half of it.
const MAX_WORK: usize = 1 << 26;

/// The most keywords of all variants, with repeated ones.
const MAX_KEYWORDS: usize = 1 << 20;

/// The most words for the keywords of all variants, 32 MB.
const MAX_WORDS: usize = 1 << 22;

fn too_many() -> Error {
    Error::Unsupported("too many shader variants".into())
}

/// One program for Quest, which holds both stages.
pub(super) struct Link<'a, T> {
    pub(super) vertex: &'a T,
    pub(super) fragment: &'a T,
    /// The variant that Direct3D would use, which may have screen shadows.
    pub(super) donor: &'a T,
    /// Whether Direct3D might use another program than `fragment`, which fits
    /// just as well.
    pub(super) is_unclear: bool,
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
///
/// If several pixel variants fit all keywords of a vertex variant equally well,
/// Unity draws with one of them, but it is not clear which. This takes the first.
pub(super) fn links<'a, T, C: Eq + Hash>(
    vertices: &'a [T],
    fragments: &'a [T],
    words: fn(&T) -> &[String],
    contents: fn(&'a T) -> C,
) -> Result<Vec<Link<'a, T>>> {
    let refuse = |stage, keywords: &[String]| {
        let keywords = keywords.join(" ");
        Error::Unsupported(format!("no {stage} variant for [{keywords}]"))
    };
    // Every variant is in a program, or the shader is refused.
    if vertices.len() > MAX_LINKS {
        return Err(too_many());
    }
    let mut search = Search::new(&[vertices, fragments], words)?;
    let vertex_sets = search.stage(vertices, words);
    let donors = search.stage(fragments, words);
    if donors.sets.len() > MAX_LINKS {
        return Err(too_many());
    }
    // Which programs are the same, by the first one like it.
    let mut known = HashMap::new();
    let contents = fragments.iter().map(contents).enumerate();
    let kinds: Vec<_> = contents
        .map(|(index, contents)| *known.entry(contents).or_insert(index))
        .collect();
    let mut lost: BTreeSet<_> = donors.sets.keys().copied().collect();
    let mut links = Vec::new();
    for vertex in vertices {
        let own = vertex_sets.set(words(vertex))?;
        let link = |donor: &Set, fragment: &Set, others: &[&Set]| {
            let kind = kinds.get(fragment.last);
            Ok(Link {
                vertex,
                fragment: item(fragments, fragment)?,
                donor: item(fragments, donor)?,
                is_unclear: others.iter().any(|other| kinds.get(other.last) != kind),
            })
        };
        // In the order of the keywords that each adds.
        let mut found = BTreeMap::new();
        for (&keywords, donor) in &donors.sets {
            search.spend(search.width)?;
            let mut both = own.bits.clone();
            for (word, more) in both.iter_mut().zip(&donor.bits) {
                *word |= more;
            }
            if !search.is_used(own, &both, &vertex_sets)?
                || !search.is_used(donor, &both, &donors)?
            {
                continue;
            }
            lost.remove(keywords);
            let link = if search.remove_shadows(&mut both) {
                let fitting = search.fitting(&both, &donors)?;
                let fragment = fitting.iter().max_by_key(|set| set.last);
                let fragment = fragment.ok_or_else(|| refuse("fragment", &search.names(&both)))?;
                link(donor, fragment, &fitting)?
            } else {
                link(donor, donor, &[])?
            };
            search.spend(own.len.saturating_add(donor.len))?;
            let added = donor.bits.iter().zip(&own.bits);
            let added: Vec<_> = added.map(|(donor, own)| donor & !own).collect();
            found.insert(numbers(&added), link);
        }
        if found.is_empty() {
            let mut tied = search.fitting(&own.bits, &donors)?;
            tied.sort_by_key(|set| set.first);
            let (mut picked, mut fitting) = (None, Vec::new());
            for &donor in &tied {
                // The version without shadows has to be the one of this variant.
                // Another tied one's may fit the vertex variant better.
                let mut wanted = donor.bits.clone();
                let own = match search.remove_shadows(&mut wanted) {
                    true => search.fitting(&wanted, &donors)?,
                    false => vec![donor],
                };
                picked = picked.or(own.first().map(|&fragment| (donor, fragment)));
                fitting.extend(own);
            }
            let (donor, fragment) = picked.ok_or_else(|| refuse("fragment", words(vertex)))?;
            lost.remove(words(item(fragments, donor)?));
            found.insert(Vec::new(), link(donor, fragment, &fitting)?);
        }
        links.extend(found.into_values());
        if links.len() > MAX_LINKS {
            return Err(too_many());
        }
    }
    match lost.first() {
        Some(keywords) => Err(refuse("vertex", keywords)),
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
    let mut search = Search::new(&[vertices, fragments, geometries], words)?;
    let vertex_sets = search.stage(vertices, words);
    let fragment_sets = search.stage(fragments, words);
    let geometry_sets = search.stage(geometries, words);
    let mut found = Vec::new();
    for link in links {
        let vertex = vertex_sets.set(words(link.vertex))?;
        let donor = fragment_sets.set(words(link.donor))?;
        let union =
            |a: &[u64], b: &[u64]| -> Vec<_> { a.iter().zip(b).map(|(a, b)| a | b).collect() };
        let both = union(&vertex.bits, &donor.bits);
        let mut last = None;
        for geometry in geometry_sets.sets.values() {
            search.spend(search.width)?;
            let wanted = union(&both, &geometry.bits);
            if !search.is_used(geometry, &wanted, &geometry_sets)?
                || !search.is_used(vertex, &wanted, &vertex_sets)?
                || !search.is_used(donor, &wanted, &fragment_sets)?
            {
                continue;
            }
            if wanted != both {
                return Err(Error::Unsupported(
                    "keywords that only geometry programs tell apart".into(),
                ));
            }
            last = last.max(Some(geometry.last));
        }
        let last = last.and_then(|last| geometries.get(last));
        found.push(last.ok_or_else(|| {
            let keywords = search.names(&both).join(" ");
            Error::Unsupported(format!("no geometry variant for [{keywords}]"))
        })?);
    }
    Ok(found)
}

/// The keywords of a variant.
#[derive(Clone)]
struct Set {
    /// Where the first and last variants with exactly these are. If two have the
    /// same keywords, the last one counts.
    first: usize,
    last: usize,
    len: usize,
    /// One for each keyword of the pass.
    bits: Vec<u64>,
}

impl Set {
    fn fits(&self, wanted: &[u64]) -> bool {
        let mut pairs = self.bits.iter().zip(wanted);
        pairs.all(|(own, wanted)| own & !wanted == 0)
    }
}

/// The variants of a stage, each set of keywords once.
struct Stage<'a> {
    sets: BTreeMap<&'a [String], Set>,
    /// The same, with the longest first. What rules a variant out is then found
    /// early.
    longest: Vec<Set>,
}

impl Stage<'_> {
    fn set(&self, words: &[String]) -> Result<&Set> {
        let missing = || Error::Malformed("shader variant of another pass".into());
        self.sets.get(words).ok_or_else(missing)
    }
}

/// The variant that counts for these keywords.
fn item<'a, T>(variants: &'a [T], set: &Set) -> Result<&'a T> {
    let missing = || Error::Malformed("shader variant of another pass".into());
    variants.get(set.last).ok_or_else(missing)
}

/// The keywords in a set. They are numbered in the order of their names.
fn numbers(set: &[u64]) -> Vec<usize> {
    let parts = set.iter().enumerate();
    let all = parts.flat_map(|(index, part)| {
        let mut left = *part;
        std::iter::from_fn(move || {
            let bit = (left != 0).then(|| left.trailing_zeros() as usize)?;
            left &= left - 1;
            Some(index * 64 + bit)
        })
    });
    all.collect()
}

/// Compares sets of keywords, up to a limit.
struct Search<'a> {
    /// The bit of each keyword.
    bits: BTreeMap<&'a str, usize>,
    /// Words in a set.
    width: usize,
    /// How many more words it may compare.
    left: usize,
}

impl<'a> Search<'a> {
    fn new<T>(stages: &[&'a [T]], words: fn(&T) -> &[String]) -> Result<Self> {
        let all = stages.iter().flat_map(|stage| stage.iter());
        let count: usize = all.clone().map(|variant| words(variant).len()).sum();
        if count > MAX_KEYWORDS {
            return Err(too_many());
        }
        let all = all.flat_map(words);
        let mut bits: BTreeMap<_, _> = all.map(|word| (word.as_str(), 0)).collect();
        for (index, bit) in bits.values_mut().enumerate() {
            *bit = index;
        }
        let width = bits.len().div_ceil(64).max(1);
        let sets: usize = stages.iter().map(|stage| stage.len()).sum();
        if sets.saturating_mul(width) > MAX_WORDS {
            return Err(too_many());
        }
        Ok(Self {
            bits,
            width,
            left: MAX_WORK,
        })
    }

    fn stage<T>(&self, variants: &'a [T], words: fn(&T) -> &[String]) -> Stage<'a> {
        let mut sets: BTreeMap<_, Set> = BTreeMap::new();
        for (index, variant) in variants.iter().enumerate() {
            let words = words(variant);
            let set = sets.entry(words).or_insert_with(|| {
                let mut bits = vec![0; self.width];
                for bit in words.iter().filter_map(|word| self.bits.get(word.as_str())) {
                    if let Some(part) = bits.get_mut(bit / 64) {
                        *part |= 1 << (bit % 64);
                    }
                }
                Set {
                    first: index,
                    last: index,
                    len: words.len(),
                    bits,
                }
            });
            set.last = index;
        }
        let mut longest: Vec<_> = sets.values().cloned().collect();
        longest.sort_by_key(|set| std::cmp::Reverse(set.len));
        Stage { sets, longest }
    }

    fn spend(&mut self, work: usize) -> Result<()> {
        self.left = self.left.checked_sub(work).ok_or_else(too_many)?;
        Ok(())
    }

    /// Whether Direct3D would use this variant for `wanted`, which has all of its
    /// keywords. That is not clear if another one fits just as well.
    fn is_used(&mut self, own: &Set, wanted: &[u64], stage: &Stage) -> Result<bool> {
        for other in &stage.longest {
            if other.len < own.len {
                break;
            }
            self.spend(self.width)?;
            if other.last != own.last && other.fits(wanted) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The variants with the most keywords out of `wanted`, and no others.
    fn fitting<'s>(&mut self, wanted: &[u64], stage: &'s Stage) -> Result<Vec<&'s Set>> {
        let mut found: Vec<&Set> = Vec::new();
        for set in &stage.longest {
            if found.first().is_some_and(|best| set.len < best.len) {
                break;
            }
            self.spend(self.width)?;
            if set.fits(wanted) {
                found.push(set);
            }
        }
        Ok(found)
    }

    /// Whether it had them.
    fn remove_shadows(&self, set: &mut [u64]) -> bool {
        let Some(bit) = self.bits.get(SCREEN_SHADOWS) else {
            return false;
        };
        let Some(part) = set.get_mut(bit / 64) else {
            return false;
        };
        let old = *part;
        *part &= !(1 << (bit % 64));
        *part != old
    }

    /// The names of the keywords in a set, sorted.
    fn names(&self, set: &[u64]) -> Vec<String> {
        let names: Vec<_> = self.bits.keys().collect();
        let names = numbers(set)
            .into_iter()
            .filter_map(|bit| names.get(bit).copied());
        names.map(|name| (*name).to_owned()).collect()
    }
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

    /// The keywords of a variant and its program.
    type Made = (Vec<String>, String);

    fn words(variant: &Made) -> &[String] {
        &variant.0
    }

    /// Links variants given as keywords, and shows each program as
    /// `vertex+extra>fragment`, with a `?` if it is not clear which fits. The
    /// keywords stand for the program too, unless `=` gives another.
    fn linked<S: AsRef<str>>(vertices: &[S], fragments: &[S]) -> Result<Vec<String>> {
        let variants = |list: &[S]| -> Vec<Made> {
            let made = |text: &S| {
                let text = text.as_ref();
                let (words, program) = text.split_once('=').unwrap_or((text, text));
                let words = words.split_whitespace().map(str::to_owned);
                (words.collect(), program.to_owned())
            };
            list.iter().map(made).collect()
        };
        let (vertices, fragments) = (variants(vertices), variants(fragments));
        let links = links(&vertices, &fragments, words, |variant| variant.1.as_str())?;
        let show = |link: &Link<Made>| {
            format!(
                "{}+{}>{}{}",
                link.vertex.0.join(" "),
                link.extra(words).join(" "),
                link.fragment.0.join(" "),
                if link.is_unclear { "?" } else { "" }
            )
        };
        Ok(links.iter().map(show).collect())
    }

    /// Each choice of `size` out of `count` keywords, after some that all have.
    fn choices(count: u32, size: u32, shared: &str) -> Vec<String> {
        let masks = (0u32..1 << count).filter(|mask| mask.count_ones() == size);
        let show = |mask: u32| {
            let chosen = (0..count).filter(|bit| mask >> bit & 1 == 1);
            let chosen: Vec<_> = chosen.map(|bit| format!("K{bit:02}")).collect();
            format!("{shared} {}", chosen.join(" "))
        };
        masks.map(show).collect()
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
    fn links_the_first_of_several_that_fit_equally_well() {
        let vertices = ["A", "B", "A B V"];
        let links = linked(&vertices, &["B", "A"]).unwrap();
        assert_eq!(links, ["A+>A", "B+>B", "A B V+>B?"]);
        // It makes no difference if both have the same program.
        let links = linked(&vertices, &["B=same", "A=same"]).unwrap();
        assert_eq!(links, ["A+>A", "B+>B", "A B V+>B"]);
        // Unity stores variants again for other hardware, and the last one counts.
        let links = linked(&vertices, &["B=1", "A=1", "A=2", "B=2"]).unwrap();
        assert_eq!(links, ["A+>A", "B+>B", "A B V+>B"]);
        let error = linked(&["A", "V"], &["A"]).unwrap_err().to_string();
        assert!(error.contains("no fragment variant for [V]"), "{error}");
    }

    #[test]
    fn takes_the_version_without_shadows_of_the_variant_it_picked() {
        let on = |words: &str| format!("{words} {SCREEN_SHADOWS}");
        let vertices = [on("A B V"), on("A"), on("B"), "A".into(), "B".into()];
        // `B` comes last, but `A` with shadows is what the first one links.
        let fragments = [on("A"), on("B"), "A".into(), "B".into()];
        let links = linked(&vertices, &fragments).unwrap();
        assert_eq!(links[0], format!("A B V {SCREEN_SHADOWS}+>A?"));
    }

    #[test]
    fn accepts_a_large_pass_that_is_cheap_to_link() {
        // 512 by 512, for which the worst case would be 2^28 comparisons.
        let all: Vec<_> = (0..=9).flat_map(|size| choices(9, size, "")).collect();
        assert_eq!(linked(&all, &all).unwrap().len(), 512);
        // More keywords than there are bits in a word.
        let many: Vec<_> = (0..200).map(|n| format!("K{n:03}")).collect();
        let links = linked(&many, &[String::new(), many[150].clone()]).unwrap();
        for link in ["K086+>", "K150+>K150"] {
            assert!(links.contains(&link.into()), "{link}");
        }
    }

    #[test]
    fn refuses_too_many_combinations_quickly() {
        let refused = |vertices: &[String], fragments: &[String]| {
            let error = linked(vertices, fragments).unwrap_err().to_string();
            assert!(error.contains("too many shader variants"), "{error}");
        };
        let words =
            |stage, count| -> Vec<_> { (0..count).map(|n| format!("{stage}{n}")).collect() };
        // Each fits each, so there would be 90,000 programs.
        refused(&words("V", 300), &words("F", 300));
        refused(&words("V", 5000), &words("F", 1));
        refused(&words("V", 1), &words("F", 5000));
        // As long as each other, so every comparison is needed.
        refused(&choices(14, 7, "V"), &choices(14, 7, "F"));
        // As many keywords as can be, so that the sets are wide.
        refused(&words("V", 4096), &words("F", 4096));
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
        let links = linked(&["A", &*shadows], &["A", &*shadows]).unwrap();
        assert_eq!(links, ["A+>A", &format!("{shadows}+>A")]);
        let links = linked(&["A"][..], &["A", &*shadows]).unwrap();
        assert_eq!(links, ["A+>A", &format!("A+{SCREEN_SHADOWS}>A")]);
    }
}
