use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::Result;

use crate::{
    ir::{MemberLayout, Module, Scalar, TextureShape},
    sm5::{Components, Declaration, Dimension, RegisterFile as R, ReturnType, SamplerMode},
    stereo::GLOBALS_ROWS,
};

use super::{
    EmittedBuffer, EmittedTexture, Needs, Options, SharedBuffer, Stereo, reg, unsupported, width,
};

pub(super) const EYE_BUFFER: &str = "UnityStereoEyeIndex";
pub(super) const GLOBALS_BUFFER: &str = "UnityStereoGlobals";
pub(super) const SCALE_OFFSET: &str = "unity_StereoScaleOffset";
pub(super) const CAMERA_POSITION: &str = "unity_StereoWorldSpaceCameraPos";
const MATRICES: [&str; 8] = [
    "unity_StereoMatrixP",
    "unity_StereoMatrixV",
    "unity_StereoMatrixInvV",
    "unity_StereoMatrixVP",
    "unity_StereoCameraProjection",
    "unity_StereoCameraInvProjection",
    "unity_StereoWorldToCamera",
    "unity_StereoCameraToWorld",
];
const MAX_ROWS: u32 = 4096;

pub(super) fn stereo_row(name: &str) -> Option<u32> {
    match name {
        CAMERA_POSITION => Some(64),
        SCALE_OFFSET => Some(66),
        _ => MATRICES
            .iter()
            .position(|known| *known == name)
            .map(|index| index as u32 * 8),
    }
}

pub(super) struct Bindings {
    pub buffers: Vec<EmittedBuffer>,
    pub uniforms: Vec<(u32, MemberLayout)>,
    pub blocks: Vec<u32>,
    pub structured: Vec<(u32, String)>,
    pub strides: Vec<u32>,
    pub textures: Vec<EmittedTexture>,
    pub screen: Vec<bool>,
    pub globals: Option<u32>,
    pub eye: Option<u32>,
    pub screen_params: Option<(u32, u32, u8)>,
    pub dynamic: BTreeSet<u32>,
}

impl Bindings {
    pub fn new(module: &Module, options: &Options, needs: &Needs) -> Result<Self> {
        if module.textures.len().saturating_add(module.buffers.len()) > 128 {
            return Err(unsupported("more than 128 resources"));
        }
        let mut used = BTreeSet::new();
        for (register, _) in &module.buffers {
            if *register >= 128 || !used.insert(*register) {
                return Err(unsupported("invalid structured buffer register"));
            }
        }
        let registers = (0..128).filter(|slot| !used.contains(slot));
        let mut result = Self {
            buffers: Vec::new(),
            uniforms: Vec::new(),
            blocks: Vec::new(),
            structured: module.buffers.clone(),
            strides: module
                .buffers
                .iter()
                .enumerate()
                .map(|(index, _)| needs.strides.get(&index).copied().unwrap_or(4))
                .collect(),
            textures: Vec::new(),
            screen: Vec::new(),
            globals: None,
            eye: None,
            screen_params: None,
            dynamic: BTreeSet::new(),
        };
        for (register, texture) in registers.zip(&module.textures) {
            let mut texture = texture.clone();
            let screen = options.stereo == Stereo::SinglePass
                && texture.shape == TextureShape::D2Array
                && options.screen_textures.contains(&texture.name);
            if screen {
                texture.shape = TextureShape::D2;
            }
            result.screen.push(screen);
            result.textures.push(EmittedTexture {
                register,
                sampler: None,
                texture,
            });
        }
        let mut offsets = BTreeMap::new();
        for uniform in &module.uniforms {
            width(uniform.columns)?;
            if uniform.is_matrix && uniform.columns != 4 {
                return Err(unsupported("a matrix with fewer than four columns"));
            }
            let standard = options.stereo != Stereo::Mono && stereo_row(&uniform.name).is_some();
            let array = uniform.is_matrix || uniform.array_size > 0;
            let bytes = if array {
                uniform
                    .array_size
                    .max(1)
                    .checked_mul(if uniform.is_matrix { 64 } else { 16 })
                    .ok_or_else(|| unsupported("constant buffer array size"))?
            } else {
                u32::from(uniform.columns) * 4
            };
            let laid_out = if standard {
                None
            } else {
                find_layout(&options.layouts, &uniform.name)
            };
            let (slot, member) = if let Some((shared, member)) = laid_out {
                validate_shared(shared, member, bytes)?;
                if uniform.columns > member.columns
                    || uniform.is_matrix != member.is_matrix
                    || uniform.array_size > member.array_size
                {
                    return Err(unsupported(format!(
                        "uniform {} does not match layout in {}",
                        uniform.name, shared.layout.name
                    )));
                }
                let buffer = result.buffer(&shared.layout.name)?;
                buffer.size = buffer.size.max(shared.size);
                let member = MemberLayout {
                    name: uniform.name.clone(),
                    offset: member.offset,
                    scalar: uniform.scalar,
                    columns: uniform.columns,
                    is_matrix: uniform.is_matrix,
                    array_size: uniform.array_size,
                };
                add_member(buffer, member.clone())?;
                (buffer.slot, member)
            } else {
                let name = if standard { GLOBALS_BUFFER } else { "$Globals" };
                let buffer = result.buffer(name)?;
                let cursor = offsets.entry(buffer.slot).or_insert(0_u32);
                let offset = if name == GLOBALS_BUFFER {
                    stereo_row(&uniform.name)
                        .ok_or_else(|| unsupported(format!("{} in {name}", uniform.name)))?
                        * 16
                } else if name == EYE_BUFFER {
                    if uniform.name != "unity_StereoEyeIndex" || array || uniform.columns != 1 {
                        return Err(unsupported(format!("{} in {name}", uniform.name)));
                    }
                    0
                } else {
                    if array || (*cursor % 16) + bytes > 16 {
                        *cursor = cursor.next_multiple_of(16);
                    }
                    *cursor
                };
                let end = offset
                    .checked_add(bytes)
                    .filter(|end| *end <= MAX_ROWS * 16)
                    .ok_or_else(|| {
                        unsupported(format!("constant buffer {name} exceeds {MAX_ROWS} rows"))
                    })?;
                *cursor = end;
                let member = MemberLayout {
                    name: uniform.name.clone(),
                    offset,
                    scalar: uniform.scalar,
                    columns: uniform.columns,
                    is_matrix: uniform.is_matrix,
                    array_size: uniform.array_size,
                };
                add_member(buffer, member.clone())?;
                (buffer.slot, member)
            };
            result.uniforms.push((slot, member));
        }
        for block in &module.blocks {
            if block.rows == 0 || block.rows > MAX_ROWS {
                return Err(unsupported(format!("invalid row count in {}", block.name)));
            }
            if result
                .buffers
                .iter()
                .any(|buffer| buffer.name == block.name)
            {
                return Err(unsupported(format!(
                    "duplicate instancing buffer {}",
                    block.name
                )));
            }
            let buffer = result.buffer(&block.name)?;
            buffer.size = MAX_ROWS / block.rows * block.rows * 16;
            buffer.element_rows = Some(block.rows);
            let slot = buffer.slot;
            result.blocks.push(slot);
        }
        if needs.gl_frag_coord {
            let found = result
                .uniforms
                .iter()
                .find(|(_, member)| member.name == "_ScreenParams");
            result.screen_params = Some(if let Some((slot, member)) = found {
                if member.scalar != Scalar::Float
                    || member.columns < 2
                    || member.is_matrix
                    || member.array_size != 0
                {
                    return Err(unsupported("invalid _ScreenParams for gl_FragCoord"));
                }
                (
                    *slot,
                    member.offset / 16,
                    (member.offset % 16 / 4 + 1) as u8,
                )
            } else if let Some((shared, member)) = find_layout(&options.layouts, "_ScreenParams") {
                if member.scalar != Scalar::Float
                    || member.columns < 2
                    || member.is_matrix
                    || member.array_size != 0
                {
                    return Err(unsupported("invalid _ScreenParams for gl_FragCoord"));
                }
                let bytes = u32::from(member.columns) * 4;
                validate_shared(shared, member, bytes)?;
                let buffer = result.buffer(&shared.layout.name)?;
                buffer.size = buffer.size.max(shared.size);
                add_member(buffer, member.clone())?;
                (
                    buffer.slot,
                    member.offset / 16,
                    (member.offset % 16 / 4 + 1) as u8,
                )
            } else {
                if options
                    .layouts
                    .iter()
                    .any(|shared| shared.layout.name == "UnityPerCamera")
                {
                    return Err(unsupported(
                        "missing _ScreenParams in UnityPerCamera layout",
                    ));
                }
                let buffer = result.buffer("UnityPerCamera")?;
                let offset = buffer.size;
                if offset >= MAX_ROWS * 16 {
                    return Err(unsupported("no space for _ScreenParams"));
                }
                add_member(
                    buffer,
                    MemberLayout {
                        name: "_ScreenParams".into(),
                        offset,
                        scalar: Scalar::Float,
                        columns: 4,
                        is_matrix: false,
                        array_size: 0,
                    },
                )?;
                (buffer.slot, offset / 16, 1)
            });
        }
        let screens = result.screen.contains(&true);
        if needs.globals || screens {
            let globals = result.buffer(GLOBALS_BUFFER)?;
            for name in &needs.stereo_members {
                add_stereo(globals, name)?;
            }
            if screens {
                add_stereo(globals, SCALE_OFFSET)?;
            }
            globals.size = GLOBALS_ROWS * 16;
            result.globals = Some(globals.slot);
        }
        if (needs.eye || screens) && options.stereo == Stereo::SinglePass {
            let eye = result.buffer(EYE_BUFFER)?;
            add_member(
                eye,
                MemberLayout {
                    name: "unity_StereoEyeIndex".into(),
                    offset: 0,
                    scalar: Scalar::Int,
                    columns: 1,
                    is_matrix: false,
                    array_size: 0,
                },
            )?;
            result.eye = Some(eye.slot);
        }
        Ok(result)
    }

    fn buffer(&mut self, name: &str) -> Result<&mut EmittedBuffer> {
        let index = match self.buffers.iter().position(|buffer| buffer.name == name) {
            Some(index) => index,
            None => {
                if self.buffers.len() >= 14 {
                    return Err(unsupported("more than 14 constant buffers"));
                }
                let index = self.buffers.len();
                self.buffers.push(EmittedBuffer {
                    slot: index as u32,
                    name: name.into(),
                    size: 0,
                    members: Vec::new(),
                    element_rows: None,
                });
                index
            }
        };
        self.buffers
            .get_mut(index)
            .ok_or_else(|| unsupported("invalid constant buffer slot"))
    }

    pub fn sampler(&mut self, index: usize, comparison: bool) -> Result<u32> {
        let next = self
            .textures
            .iter()
            .filter(|entry| entry.sampler.is_some())
            .count() as u32;
        let binding = self
            .textures
            .get_mut(index)
            .ok_or_else(|| unsupported("invalid texture ID"))?;
        if comparison != binding.texture.shadow {
            return Err(unsupported(format!(
                "mixed comparison and ordinary sampling of {}",
                binding.texture.name
            )));
        }
        if let Some(sampler) = binding.sampler {
            return Ok(sampler);
        }
        if next == 16 {
            return Err(unsupported("more than 16 samplers"));
        }
        binding.sampler = Some(next);
        Ok(next)
    }

    pub fn declarations(&self) -> impl Iterator<Item = Declaration> + '_ {
        let buffers = self
            .buffers
            .iter()
            .map(|buffer| Declaration::ConstantBuffer {
                register: reg(
                    R::ConstantBuffer,
                    [buffer.slot, buffer.size / 16],
                    Components::Swizzle(crate::sm5::Component::ALL),
                ),
                dynamic: self.dynamic.contains(&buffer.slot),
            });
        let textures = self.textures.iter().map(|texture| Declaration::Resource {
            dimension: dimension(texture.texture.shape),
            samples: 0,
            register: reg(
                R::Resource,
                [texture.register],
                Components::Mask(crate::sm5::ComponentMask::ALL),
            ),
            return_type: [ReturnType::Float; 4],
        });
        let structured =
            self.structured
                .iter()
                .zip(&self.strides)
                .map(|((register, _), stride)| Declaration::ResourceStructured {
                    register: reg(
                        R::Resource,
                        [*register],
                        Components::Mask(crate::sm5::ComponentMask::ALL),
                    ),
                    stride: *stride,
                });
        let samplers = self.textures.iter().filter_map(|texture| {
            Some(Declaration::Sampler {
                mode: if texture.texture.shadow {
                    SamplerMode::Comparison
                } else {
                    SamplerMode::Default
                },
                register: reg(R::Sampler, [texture.sampler?], Components::None),
            })
        });
        buffers.chain(samplers).chain(textures).chain(structured)
    }
}

pub(super) fn dimension(shape: TextureShape) -> Dimension {
    match shape {
        TextureShape::D2 => Dimension::Texture2d,
        TextureShape::D2Array => Dimension::Texture2dArray,
        TextureShape::D3 => Dimension::Texture3d,
        TextureShape::Cube => Dimension::TextureCube,
        TextureShape::CubeArray => Dimension::TextureCubeArray,
    }
}

fn find_layout<'a>(
    layouts: &'a [SharedBuffer],
    name: &str,
) -> Option<(&'a SharedBuffer, &'a MemberLayout)> {
    layouts.iter().find_map(|shared| {
        shared
            .layout
            .members
            .iter()
            .find(|member| member.name == name)
            .map(|member| (shared, member))
    })
}

fn validate_shared(shared: &SharedBuffer, member: &MemberLayout, bytes: u32) -> Result<()> {
    if shared.size == 0 || !shared.size.is_multiple_of(16) || shared.size > MAX_ROWS * 16 {
        return Err(unsupported(format!(
            "invalid declared size for {}",
            shared.layout.name
        )));
    }
    if !member.offset.is_multiple_of(4)
        || member
            .offset
            .checked_add(bytes)
            .is_none_or(|end| end > shared.size)
    {
        return Err(unsupported(format!(
            "member {} exceeds layout of {}",
            member.name, shared.layout.name
        )));
    }
    Ok(())
}

fn add_stereo(buffer: &mut EmittedBuffer, name: &str) -> Result<()> {
    let offset =
        stereo_row(name).ok_or_else(|| unsupported(format!("unknown stereo member {name}")))? * 16;
    add_member(
        buffer,
        MemberLayout {
            name: name.into(),
            offset,
            scalar: Scalar::Float,
            columns: if name == CAMERA_POSITION { 3 } else { 4 },
            is_matrix: MATRICES.contains(&name),
            array_size: 2,
        },
    )
}

fn add_member(buffer: &mut EmittedBuffer, member: MemberLayout) -> Result<()> {
    let count = member.array_size.max(1);
    let bytes = if member.is_matrix {
        64 * count
    } else if member.array_size > 0 {
        16 * count
    } else {
        u32::from(member.columns) * 4
    };
    let end = member.offset + bytes;
    if buffer.name == GLOBALS_BUFFER {
        let reserved = if member.offset < 64 * 16 { 128 } else { 32 };
        if bytes > reserved {
            return Err(unsupported(format!(
                "invalid stereo member {}",
                member.name
            )));
        }
    }
    for known in &buffer.members {
        if known.name == member.name {
            return if known.offset == member.offset
                && known.columns == member.columns
                && known.scalar == member.scalar
                && known.array_size == member.array_size
                && known.is_matrix == member.is_matrix
            {
                Ok(())
            } else {
                Err(unsupported(format!(
                    "conflicting definitions of {}",
                    member.name
                )))
            };
        }
    }
    buffer.members.push(member);
    buffer.size = buffer.size.max(end.next_multiple_of(16));
    Ok(())
}
