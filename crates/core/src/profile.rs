use serde::Serialize;

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Windows,
    Android,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphicsApi {
    D3d11,
    Gles3,
    /// Reserved. No profile uses it yet.
    Vulkan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StereoMode {
    /// Double-wide target, one draw per eye (`UNITY_SINGLE_PASS_STEREO`).
    SinglePass,
    /// Texture array, two instances per draw (`STEREO_INSTANCING_ON`).
    SinglePassInstanced,
    /// Texture array, driver-replicated draws (`STEREO_MULTIVIEW_ON`).
    Multiview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pipeline {
    BuiltIn,
    Universal,
}

/// Everything about a destination that can change converted bytes.
///
/// Game versions are deliberately absent: callers map them to a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct TargetProfile {
    /// Stable public identifier. Never rename or reuse one.
    pub id: &'static str,
    pub platform: Platform,
    pub graphics: GraphicsApi,
    pub stereo: StereoMode,
    pub pipeline: Pipeline,
}

impl TargetProfile {
    pub const ALL: &'static [Self] = &[
        Self {
            id: "pc-birp-sp",
            platform: Platform::Windows,
            graphics: GraphicsApi::D3d11,
            stereo: StereoMode::SinglePass,
            pipeline: Pipeline::BuiltIn,
        },
        Self {
            id: "pc-birp-spi",
            platform: Platform::Windows,
            graphics: GraphicsApi::D3d11,
            stereo: StereoMode::SinglePassInstanced,
            pipeline: Pipeline::BuiltIn,
        },
        Self {
            id: "pc-urp-spi",
            platform: Platform::Windows,
            graphics: GraphicsApi::D3d11,
            stereo: StereoMode::SinglePassInstanced,
            pipeline: Pipeline::Universal,
        },
        Self {
            id: "quest-birp-multiview",
            platform: Platform::Android,
            graphics: GraphicsApi::Gles3,
            stereo: StereoMode::Multiview,
            pipeline: Pipeline::BuiltIn,
        },
        Self {
            id: "quest-urp-multiview",
            platform: Platform::Android,
            graphics: GraphicsApi::Gles3,
            stereo: StereoMode::Multiview,
            pipeline: Pipeline::Universal,
        },
    ];

    pub fn by_id(id: &str) -> Result<&'static Self> {
        Self::ALL
            .iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| Error::UnknownProfile(id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_resolvable() {
        for profile in TargetProfile::ALL {
            assert_eq!(TargetProfile::by_id(profile.id).unwrap(), profile);
        }
        assert!(TargetProfile::by_id("pc").is_err());
    }

    #[test]
    fn stereo_mode_matches_graphics_api() {
        for p in TargetProfile::ALL {
            let multiview = p.stereo == StereoMode::Multiview;
            assert_eq!(multiview, p.graphics != GraphicsApi::D3d11, "{}", p.id);
        }
    }
}
