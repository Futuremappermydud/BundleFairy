//! Finds textures that hold an image for each eye, although their names do not
//! tell.
//!
//! Image effects read the screen from names like `_MainTex`. Where the author
//! used Unity's macros for it, the variant for single-pass instanced stereo has a
//! texture array in place of a 2D texture. The Quest one needs the same.

use std::collections::{BTreeSet, HashMap};

use bundle_fairy_unity::{ShaderBinding, ShaderBindingKind};

use crate::shader::object::{TEXTURE_2D, TEXTURE_2D_ARRAY};

/// The names of texture arrays in instanced pixel programs, by the group and the
/// other keywords of each variant.
#[derive(Default)]
pub(super) struct InstancedArrays(HashMap<(usize, Vec<String>), BTreeSet<String>>);

impl InstancedArrays {
    /// Unity repeats a variant for each hardware tier. All have to agree.
    pub(super) fn add(&mut self, group: usize, keywords: Vec<String>, bindings: &[ShaderBinding]) {
        let arrays = textures(bindings, TEXTURE_2D_ARRAY).map(str::to_owned);
        let arrays: BTreeSet<_> = arrays.collect();
        self.0
            .entry((group, keywords))
            .and_modify(|known| known.retain(|name| arrays.contains(name)))
            .or_insert(arrays);
    }

    /// The 2D textures that are arrays in the instanced version of a variant.
    /// They can be in another slot there.
    pub(super) fn screens<'a>(
        &self,
        group: usize,
        keywords: &[String],
        bindings: &'a [ShaderBinding],
    ) -> BTreeSet<&'a str> {
        let Some(arrays) = self.0.get(&(group, keywords.to_vec())) else {
            return BTreeSet::new();
        };
        let known = textures(bindings, TEXTURE_2D);
        known.filter(|name| arrays.contains(*name)).collect()
    }
}

fn textures(bindings: &[ShaderBinding], wanted: i32) -> impl Iterator<Item = &str> {
    bindings.iter().filter_map(move |binding| {
        let ShaderBindingKind::Texture {
            dimension,
            multisampled: false,
            ..
        } = binding.kind
        else {
            return None;
        };
        (dimension == wanted).then_some(binding.name.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(name: &str, register: i32, dimension: i32, multisampled: bool) -> ShaderBinding {
        ShaderBinding {
            name: name.into(),
            register,
            kind: ShaderBindingKind::Texture {
                dimension,
                sampler: register,
                multisampled,
            },
        }
    }

    #[test]
    fn matches_names_in_other_slots_of_the_same_variant() {
        let single = [
            texture("_MainTex", 0, 2, false),
            texture("_Noise", 1, 2, false),
        ];
        let instanced = [
            texture("_Noise", 0, 2, false),
            texture("_MainTex", 1, 5, false),
        ];
        let effect = ["FX".to_owned()];
        let mut arrays = InstancedArrays::default();
        arrays.add(0, effect.to_vec(), &instanced);
        let found = arrays.screens(0, &effect, &single);
        assert_eq!(found, BTreeSet::from(["_MainTex"]));
        assert!(arrays.screens(0, &[], &single).is_empty());
        assert!(arrays.screens(1, &effect, &single).is_empty());
        // Another tier, which does not agree.
        arrays.add(0, effect.to_vec(), &single);
        assert!(arrays.screens(0, &effect, &single).is_empty());
    }

    #[test]
    fn only_2d_textures_become_arrays() {
        let instanced = [
            texture("_Multisampled", 0, 5, true),
            texture("_MultisampledBefore", 1, 5, false),
            texture("_Cube", 2, 5, false),
            texture("_Array", 3, 5, false),
        ];
        let single = [
            texture("_Multisampled", 0, 2, false),
            texture("_MultisampledBefore", 1, 2, true),
            texture("_Cube", 2, 4, false),
            texture("_Array", 3, 5, false),
        ];
        let mut arrays = InstancedArrays::default();
        arrays.add(0, vec![], &instanced);
        assert!(arrays.screens(0, &[], &single).is_empty());
    }
}
