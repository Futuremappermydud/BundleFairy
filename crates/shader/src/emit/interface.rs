use std::collections::BTreeSet;

use bundle_fairy_core::Result;

use crate::{
    dxbc::{ComponentType, Signature, SignatureElement, SignatureLayout, SignatureSemantic as S},
    ir::{Module, Scalar, Type, Varying},
    sm5::{
        Components, Declaration, Interpolation as I, MinPrecision, RegisterFile as R, Stage,
        System, SystemName, SystemValue,
    },
};

use super::{Needs, Stereo, mask, reg, unsupported, width};

const POSITION: VaryingSystem = (S::Position, SystemName::Position, System::Interpreted);
const SLICE: VaryingSystem = (
    S::RenderTargetArrayIndex,
    SystemName::RenderTargetArrayIndex,
    System::Interpreted,
);
type VaryingSystem = (S, SystemName, System);

pub(super) struct Interface {
    pub inputs: Signature,
    pub outputs: Signature,
    pub declarations: Vec<Declaration>,
    pub input_regs: Vec<u32>,
    pub output_regs: Vec<u32>,
    pub frag_coord: Option<u32>,
    pub front_face: Option<u32>,
    pub vertex_id: Option<u32>,
    pub instance_id: Option<u32>,
    pub eye: Option<u32>,
}

impl Interface {
    pub fn new(
        module: &Module,
        vertex: &Module,
        needs: &Needs,
        stereo: Stereo,
        sm5: bool,
    ) -> Result<Self> {
        let limit = if sm5 { 32 } else { 16 };
        let vs = module.stage == Stage::Vertex;
        let mut io = Self {
            inputs: signature(),
            outputs: signature(),
            declarations: Vec::new(),
            input_regs: Vec::new(),
            output_regs: Vec::new(),
            frag_coord: None,
            front_face: None,
            vertex_id: None,
            instance_id: None,
            eye: None,
        };
        unique(&module.inputs, limit)?;
        unique(&module.outputs, limit)?;
        let slice = 1 + vertex.outputs.len() as u32;
        if vs {
            for (register, value) in module.inputs.iter().enumerate() {
                let register = register as u32;
                io.input_regs.push(register);
                io.user_input(register, value, false, limit)?;
            }
            let mut register = module.inputs.len() as u32;
            if needs.vertex_id {
                io.input(
                    register,
                    "SV_VertexID",
                    Type::new(Scalar::Uint, 1),
                    None,
                    (S::VertexId, SystemName::VertexId, System::Generated),
                    limit,
                )?;
                io.vertex_id = Some(register);
                register += 1;
            }
            if needs.instance_id || stereo == Stereo::Instanced {
                io.input(
                    register,
                    "SV_InstanceID",
                    Type::new(Scalar::Uint, 1),
                    None,
                    (S::InstanceId, SystemName::InstanceId, System::Generated),
                    limit,
                )?;
                io.instance_id = Some(register);
            }
            io.output(
                0,
                "SV_Position",
                0,
                Type::new(Scalar::Float, 4),
                S::Position,
                Some(POSITION),
                limit,
            )?;
            for (index, value) in module.outputs.iter().enumerate() {
                let register = 1 + index as u32;
                io.output(
                    register,
                    &value.name,
                    value.index,
                    value.ty,
                    S::None,
                    None,
                    limit,
                )?;
                io.output_regs.push(register);
            }
            if stereo == Stereo::Instanced {
                io.output(
                    slice,
                    "SV_RenderTargetArrayIndex",
                    0,
                    Type::new(Scalar::Uint, 1),
                    SLICE.0,
                    Some(SLICE),
                    limit,
                )?;
                io.eye = Some(slice);
            }
        } else {
            if needs.frag_coord {
                io.input(
                    0,
                    "SV_Position",
                    Type::new(Scalar::Float, 4),
                    Some(I::LinearNoPerspective),
                    POSITION,
                    limit,
                )?;
                io.frag_coord = Some(0);
            }
            for value in &module.inputs {
                let (index, provided) = vertex
                    .outputs
                    .iter()
                    .enumerate()
                    .find(|(_, provided)| {
                        provided.name.eq_ignore_ascii_case(&value.name)
                            && provided.index == value.index
                    })
                    .ok_or_else(|| {
                        unsupported(format!(
                            "missing vertex output {}{}",
                            value.name, value.index
                        ))
                    })?;
                if provided.ty.scalar != value.ty.scalar || provided.ty.width < value.ty.width {
                    return Err(unsupported(format!(
                        "incompatible vertex output {}{}",
                        value.name, value.index
                    )));
                }
                let register = 1 + index as u32;
                io.input_regs.push(register);
                io.user_input(register, value, true, limit)?;
            }
            let next = slice + u32::from(stereo == Stereo::Instanced);
            if stereo == Stereo::Instanced && needs.eye {
                io.input(
                    slice,
                    "SV_RenderTargetArrayIndex",
                    Type::new(Scalar::Uint, 1),
                    Some(I::Constant),
                    SLICE,
                    limit,
                )?;
                io.eye = Some(slice);
            }
            if needs.front_face {
                io.input(
                    next,
                    "SV_IsFrontFace",
                    Type::new(Scalar::Uint, 1),
                    Some(I::Constant),
                    (S::IsFrontFace, SystemName::IsFrontFace, System::Generated),
                    limit,
                )?;
                io.front_face = Some(next);
            }
            for value in &module.outputs {
                if !value.name.eq_ignore_ascii_case("SV_Target") || value.index >= 8 {
                    return Err(unsupported(format!(
                        "pixel output {}{}",
                        value.name, value.index
                    )));
                }
                io.output(
                    value.index,
                    "SV_Target",
                    value.index,
                    value.ty,
                    S::Target,
                    None,
                    limit,
                )?;
                io.output_regs.push(value.index);
            }
            if needs.frag_depth {
                io.outputs.elements.push(element(
                    "SV_Depth",
                    0,
                    Type::new(Scalar::Float, 1),
                    S::Depth,
                    None,
                    false,
                    limit,
                )?);
                io.declarations.push(Declaration::Output {
                    register: reg(R::OutputDepth, [], Components::Scalar),
                    system: None,
                });
            }
        }
        io.inputs.elements.sort_by_key(|item| item.register);
        io.outputs
            .elements
            .sort_by_key(|item| item.register.unwrap_or(u32::MAX));
        Ok(io)
    }

    fn user_input(
        &mut self,
        register: u32,
        value: &Varying,
        pixel: bool,
        limit: u32,
    ) -> Result<()> {
        let interpolation = pixel.then(|| {
            if value.flat || value.ty.scalar != Scalar::Float {
                I::Constant
            } else if value.centroid {
                I::LinearCentroid
            } else {
                I::Linear
            }
        });
        self.inputs.elements.push(element(
            &value.name,
            value.index,
            value.ty,
            S::None,
            Some(register),
            true,
            limit,
        )?);
        self.declarations.push(Declaration::Input {
            interpolation,
            register: reg(R::Input, [register], Components::Mask(mask(value.ty.width))),
            system: None,
        });
        Ok(())
    }

    fn input(
        &mut self,
        register: u32,
        name: &str,
        ty: Type,
        interpolation: Option<I>,
        system: VaryingSystem,
        limit: u32,
    ) -> Result<()> {
        self.inputs
            .elements
            .push(element(name, 0, ty, system.0, Some(register), true, limit)?);
        self.declarations.push(Declaration::Input {
            interpolation,
            register: reg(R::Input, [register], Components::Mask(mask(ty.width))),
            system: Some(system_value(system)),
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn output(
        &mut self,
        register: u32,
        name: &str,
        index: u32,
        ty: Type,
        semantic: S,
        system: Option<VaryingSystem>,
        limit: u32,
    ) -> Result<()> {
        self.outputs.elements.push(element(
            name,
            index,
            ty,
            semantic,
            Some(register),
            false,
            limit,
        )?);
        self.declarations.push(Declaration::Output {
            register: reg(R::Output, [register], Components::Mask(mask(ty.width))),
            system: system.map(system_value),
        });
        Ok(())
    }
}

fn system_value((_, name, system): VaryingSystem) -> SystemValue {
    SystemValue { name, system }
}

fn signature() -> Signature {
    Signature {
        layout: SignatureLayout::Basic,
        elements: Vec::new(),
    }
}

fn unique(values: &[Varying], limit: u32) -> Result<()> {
    if values.len() > limit as usize {
        return Err(unsupported(format!("more than {limit} signature elements")));
    }
    let mut seen = BTreeSet::new();
    for value in values {
        if !seen.insert((value.name.to_ascii_uppercase(), value.index)) {
            return Err(unsupported(format!(
                "duplicate signature semantic {}",
                value.name
            )));
        }
    }
    Ok(())
}

fn element(
    name: &str,
    index: u32,
    ty: Type,
    system: S,
    register: Option<u32>,
    input: bool,
    limit: u32,
) -> Result<SignatureElement> {
    width(ty.width)?;
    if register.is_some_and(|register| register >= limit) {
        return Err(unsupported(format!(
            "more than {limit} signature registers"
        )));
    }
    let mask = mask(ty.width);
    Ok(SignatureElement {
        name: name.into(),
        index,
        system,
        register,
        mask,
        component: match ty.scalar {
            Scalar::Float => ComponentType::Float,
            Scalar::Int => ComponentType::Int,
            Scalar::Uint => ComponentType::Uint,
        },
        usage: if input { mask } else { Default::default() },
        stream: 0,
        precision: MinPrecision::Default,
    })
}
