//! What has to be done to a bundle to suit a target, and in what order.

use bundle_fairy_core::{
    Error, GraphicsApi, Limits, Pipeline, Platform, ReportEntry, Result, StereoMode, TargetProfile,
};
use bundle_fairy_unity::{Bundle, SerializedFile};

use crate::{
    data::{self, Resources},
    shader::{
        api::{to_d3d11, to_gles3},
        object::D3D11,
        pipeline, stereo,
    },
};

const GLES3: u64 = to_gles3::GLES3 as u64;

/// One change to each serialized file of a bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// URP shaders become ones for the built-in pipeline.
    ToBuiltIn,
    /// D3D11 shaders gain variants for a stereo mode.
    Stereo(StereoMode),
    /// D3D11 shaders become GLES3 ones for multiview.
    ToGles3,
    /// GLES3 shaders become D3D11 ones for a stereo mode.
    ToD3d11(StereoMode),
    /// Shaders for the built-in pipeline become URP ones.
    ToUniversal,
    /// Textures become ones that a platform can use.
    Data(Platform),
}

/// What steps need besides the file they change.
pub struct Work<'a, 'b> {
    pub bundle: &'a Bundle,
    pub resources: Resources<'a>,
    /// Replaces the name that the bundle gives itself.
    pub name: Option<&'b str>,
    pub limits: &'b Limits,
    pub entries: &'b mut Vec<ReportEntry>,
}

impl Step {
    /// Returns whether it changed the file, whose shaders are for `api`.
    pub fn apply(self, file: &mut SerializedFile, api: u64, work: &mut Work) -> Result<bool> {
        let (limits, entries) = (work.limits, &mut *work.entries);
        match self {
            Self::ToBuiltIn => return pipeline::convert_to_built_in(file, api, limits, entries),
            Self::Stereo(mode) => return stereo::convert_shaders(file, limits, entries, mode),
            Self::ToUniversal => return pipeline::convert_shaders(file, api, limits, entries),
            Self::ToGles3 => to_gles3::convert_shaders(file, limits, entries)?,
            Self::ToD3d11(mode) => to_d3d11::convert_shaders(file, mode, limits, entries)?,
            Self::Data(platform) => data::convert(
                file,
                work.bundle,
                &mut work.resources,
                work.name,
                platform,
                limits,
                entries,
            )?,
        }
        Ok(true)
    }

    /// The API that shaders are for after this step, if they were for `api`.
    pub fn api_after(self, api: u64) -> u64 {
        match self {
            Self::ToGles3 => GLES3,
            Self::ToD3d11(_) => D3D11,
            Self::ToBuiltIn | Self::Stereo(_) | Self::ToUniversal | Self::Data(_) => api,
        }
    }

    /// Checks a file of the finished `bundle`, whose shaders are for `api`.
    pub fn check(
        self,
        file: &mut SerializedFile,
        api: u64,
        bundle: &Bundle,
        limits: &Limits,
    ) -> Result<()> {
        match self {
            Self::ToBuiltIn => pipeline::check_built_in(file, limits),
            Self::Stereo(mode) => {
                if stereo::convert_shaders(file, limits, &mut Vec::new(), mode)? {
                    return Err(Error::Malformed("converted bundle did not verify".into()));
                }
                Ok(())
            }
            Self::ToGles3 => to_gles3::check_shaders(file, limits),
            Self::ToD3d11(_) => to_d3d11::check_shaders(file, limits),
            Self::ToUniversal => pipeline::check_shaders(file, api, limits),
            Self::Data(platform) => data::check(file, bundle, platform, limits),
        }
    }
}

/// How to make a bundle for one platform suit a target.
#[derive(Debug)]
pub struct Plan {
    pub from: Platform,
    pub to: Platform,
    pub steps: Vec<Step>,
}

impl Plan {
    /// Refuses targets that nothing can be converted to yet.
    pub fn new(from: Platform, target: &TargetProfile) -> Result<Self> {
        match (target.platform, target.graphics, target.stereo) {
            (
                Platform::Windows,
                GraphicsApi::D3d11,
                StereoMode::SinglePass | StereoMode::SinglePassInstanced,
            )
            | (Platform::Android, GraphicsApi::Gles3, StereoMode::Multiview) => {}
            _ => {
                return Err(Error::Unsupported(format!(
                    "conversion to {} is not implemented yet",
                    target.id
                )));
            }
        }
        let to = target.platform;
        let mut steps = Vec::new();
        // This drops passes that only URP draws, and adds the grab passes that
        // the steps for stereo look for.
        if target.pipeline == Pipeline::BuiltIn {
            steps.push(Step::ToBuiltIn);
        }
        match (from, to) {
            (Platform::Windows, Platform::Windows) => steps.push(Step::Stereo(target.stereo)),
            (Platform::Windows, Platform::Android) => steps.push(Step::ToGles3),
            (Platform::Android, Platform::Windows) => steps.push(Step::ToD3d11(target.stereo)),
            (Platform::Android, Platform::Android) => {}
        }
        // This drops grab passes, so the steps for stereo have to come first.
        if target.pipeline == Pipeline::Universal {
            steps.push(Step::ToUniversal);
        }
        if from != to {
            steps.push(Step::Data(to));
        }
        Ok(Self { from, to, steps })
    }
}

/// Unity's number for the graphics API that a platform's shaders are for.
pub fn api(platform: Platform) -> u64 {
    match platform {
        Platform::Windows => D3D11,
        Platform::Android => GLES3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(from: Platform, target: &str) -> Vec<Step> {
        let target = TargetProfile::by_id(target).unwrap();
        Plan::new(from, target).unwrap().steps
    }

    #[test]
    fn plans_each_source_and_target() {
        use Platform::{Android, Windows};
        use Step::{Data, Stereo, ToBuiltIn, ToD3d11, ToGles3, ToUniversal};
        use StereoMode::{SinglePass, SinglePassInstanced};

        let instanced = SinglePassInstanced;
        for (target, from_windows, from_android) in [
            (
                "pc-birp-sp",
                vec![ToBuiltIn, Stereo(SinglePass)],
                vec![ToBuiltIn, ToD3d11(SinglePass), Data(Windows)],
            ),
            (
                "pc-birp-spi",
                vec![ToBuiltIn, Stereo(instanced)],
                vec![ToBuiltIn, ToD3d11(instanced), Data(Windows)],
            ),
            (
                "pc-urp-spi",
                vec![Stereo(instanced), ToUniversal],
                vec![ToD3d11(instanced), ToUniversal, Data(Windows)],
            ),
            (
                "quest-birp-multiview",
                vec![ToBuiltIn, ToGles3, Data(Android)],
                vec![ToBuiltIn],
            ),
            (
                "quest-urp-multiview",
                vec![ToGles3, ToUniversal, Data(Android)],
                vec![ToUniversal],
            ),
        ] {
            assert_eq!(steps(Windows, target), from_windows, "to {target}");
            assert_eq!(steps(Android, target), from_android, "to {target}");
        }
    }

    #[test]
    fn ends_with_shaders_for_the_target() {
        for target in TargetProfile::ALL {
            for from in [Platform::Windows, Platform::Android] {
                let plan = Plan::new(from, target).unwrap();
                let steps = plan.steps.iter();
                let last = steps.fold(api(from), |api, step| step.api_after(api));
                assert_eq!(last, api(target.platform), "{from:?} to {}", target.id);
            }
        }
    }

    #[test]
    fn refuses_targets_without_a_conversion() {
        let target = TargetProfile {
            id: "quest-birp-vulkan",
            graphics: GraphicsApi::Vulkan,
            ..*TargetProfile::by_id("quest-birp-multiview").unwrap()
        };
        assert!(matches!(
            Plan::new(Platform::Android, &target),
            Err(Error::Unsupported(why)) if why.contains(target.id)
        ));
    }
}
