use super::*;
use crate::glsl::STEREO_MATRICES;
use crate::ir::{Block, ExprKind, Texture, Uniform, Varying};

/// The only functions that are read, which have to be exactly these: the name,
/// what it returns, and the tokens after the first bracket.
const HELPERS: [(&str, Type, &str); 2] = [
    // From our own writer.
    (
        "bf_toDirect3d",
        VEC4,
        "vec4 row ) { return vec4 ( row . x , - row . y , 0.5 * ( row . w - row . z ) , row . w ) ; }",
    ),
    // From Unity, for OpenGL ES 3.0, which does not have `bitfieldInsert`.
    (
        "int_bitfieldInsert",
        INT,
        "int base , int insert , int offset , int bits ) { \
         uint mask = ~ ( uint ( 0xffffffffu ) << uint ( bits ) ) << uint ( offset ) ; \
         return int ( ( uint ( base ) & ~ mask ) | \
         ( ( uint ( insert ) << uint ( offset ) ) & mask ) ) ; }",
    ),
];

#[derive(Clone)]
pub(super) struct Member<'a> {
    name: &'a str,
    data: DataType,
    size: Option<u32>,
}

#[derive(Default)]
struct Qualifiers {
    storage: Option<&'static str>,
    constant: bool,
    flat: bool,
    centroid: bool,
    readonly: bool,
    location: Option<u32>,
    binding: Option<u32>,
    views: Option<u32>,
    layout: Option<&'static str>,
    precision: bool,
    interpolation: bool,
}

impl Qualifiers {
    fn local(&self) -> bool {
        self.storage.is_none()
            && !self.readonly
            && !self.flat
            && !self.centroid
            && !self.interpolation
            && self.location.is_none()
            && self.binding.is_none()
            && self.views.is_none()
            && self.layout.is_none()
    }
}

pub(super) fn data_type(name: &str) -> Option<DataType> {
    let (scalar, width) = match name {
        "float" => (Scalar::Float, 1),
        "vec2" => (Scalar::Float, 2),
        "vec3" => (Scalar::Float, 3),
        "vec4" => (Scalar::Float, 4),
        "int" => (Scalar::Int, 1),
        "ivec2" => (Scalar::Int, 2),
        "ivec3" => (Scalar::Int, 3),
        "ivec4" => (Scalar::Int, 4),
        "uint" => (Scalar::Uint, 1),
        "uvec2" => (Scalar::Uint, 2),
        "uvec3" => (Scalar::Uint, 3),
        "uvec4" => (Scalar::Uint, 4),
        "bool" => return Some(DataType::Bool(1)),
        "bvec2" => return Some(DataType::Bool(2)),
        "bvec3" => return Some(DataType::Bool(3)),
        "bvec4" => return Some(DataType::Bool(4)),
        "mat2" | "mat2x2" => return Some(DataType::Matrix(2)),
        "mat3" | "mat3x3" => return Some(DataType::Matrix(3)),
        "mat4" | "mat4x4" => return Some(DataType::Matrix(4)),
        "sampler2D" => return Some(DataType::Sampler(TextureShape::D2, false)),
        "sampler2DArray" => return Some(DataType::Sampler(TextureShape::D2Array, false)),
        "sampler3D" => return Some(DataType::Sampler(TextureShape::D3, false)),
        "samplerCube" => return Some(DataType::Sampler(TextureShape::Cube, false)),
        "samplerCubeArray" => return Some(DataType::Sampler(TextureShape::CubeArray, false)),
        "sampler2DShadow" => return Some(DataType::Sampler(TextureShape::D2, true)),
        "sampler2DArrayShadow" => return Some(DataType::Sampler(TextureShape::D2Array, true)),
        "samplerCubeShadow" => return Some(DataType::Sampler(TextureShape::Cube, true)),
        _ => return None,
    };
    Some(DataType::Vector(Type::new(scalar, width)))
}

impl<'a> Parser<'a, '_> {
    fn qualifiers(&mut self) -> Result<Qualifiers> {
        let mut out = Qualifiers::default();
        loop {
            let duplicate = match self.peek() {
                Some("layout") => {
                    self.require("layout")?;
                    self.require("(")?;
                    loop {
                        let attribute = self.identifier()?;
                        match attribute {
                            "location" | "binding" | "num_views" => {
                                self.require("=")?;
                                let value = self.constant_int()?;
                                let slot = match attribute {
                                    "location" => &mut out.location,
                                    "binding" => &mut out.binding,
                                    _ => &mut out.views,
                                };
                                if slot.replace(value).is_some() {
                                    return Err(self.bad("duplicate layout value"));
                                }
                            }
                            "std140" | "std430" => {
                                let layout = if attribute == "std140" {
                                    "std140"
                                } else {
                                    "std430"
                                };
                                if out.layout.replace(layout).is_some() {
                                    return Err(self.bad("duplicate block layout"));
                                }
                            }
                            _ => {
                                return Err(
                                    self.unknown(format_args!("layout qualifier {attribute}"))
                                );
                            }
                        }
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.require(")")?;
                    continue;
                }
                Some("in" | "out" | "uniform" | "buffer") => {
                    let storage = match self.next()?.text {
                        "in" => "in",
                        "out" => "out",
                        "uniform" => "uniform",
                        _ => "buffer",
                    };
                    if out.storage.replace(storage).is_some() {
                        return Err(self.bad("duplicate storage qualifiers"));
                    }
                    continue;
                }
                Some("lowp" | "mediump" | "highp") => &mut out.precision,
                Some("smooth" | "flat") => {
                    out.flat = self.peek() == Some("flat");
                    &mut out.interpolation
                }
                Some("centroid") => &mut out.centroid,
                Some("const") => &mut out.constant,
                Some("readonly") => &mut out.readonly,
                _ => break,
            };
            self.next()?;
            if std::mem::replace(duplicate, true) {
                return Err(self.bad("duplicate qualifier"));
            }
        }
        Ok(out)
    }

    pub(super) fn global(&mut self) -> Result<()> {
        if self.eat("precision") {
            if !matches!(self.next()?.text, "highp" | "mediump" | "lowp") {
                return Err(self.unknown("precision qualifier"));
            }
            if !matches!(
                data_type(self.identifier()?),
                Some(DataType::Vector(Type { width: 1, .. }) | DataType::Sampler(..))
            ) {
                return Err(self.unknown("default precision type"));
            }
            return self.require(";");
        }
        if self.eat("struct") {
            let name = self.identifier()?;
            self.require("{")?;
            let fields = self.members()?;
            self.require(";")?;
            if self.structs.insert(name, fields).is_some() {
                return Err(self.bad("duplicate struct"));
            }
            return Ok(());
        }

        let q = self.qualifiers()?;
        if let Some(views) = q.views {
            if views != 2
                || !self.multiview
                || self.views
                || self.module.stage != Stage::Vertex
                || q.storage != Some("in")
                || q.location.is_some()
                || q.binding.is_some()
                || q.constant
                || q.interpolation
                || q.centroid
                || q.readonly
                || q.layout.is_some()
            {
                return Err(self.unknown("multiview layout"));
            }
            self.views = true;
            return self.require(";");
        }

        let name_or_type = self.identifier()?;
        if self.eat("{") {
            return self.interface_block(name_or_type, &q);
        }
        if name_or_type == "void" && q.local() && !q.constant {
            self.require("main")?;
            if self.main {
                return Err(self.bad("duplicate main"));
            }
            self.main = true;
            self.require("(")?;
            self.eat("void");
            self.require(")")?;
            self.braces(1, false)?;
            if !matches!(self.module.body.last(), Some(Statement::Return)) {
                self.emit(Statement::Return);
            }
            return Ok(());
        }
        let data = data_type(name_or_type)
            .ok_or_else(|| self.unknown(format_args!("type or qualifier {name_or_type}")))?;
        let name = self.identifier()?;
        if self.eat("(") {
            return self.helper(name, data, &q);
        }
        match q.storage {
            Some("in" | "out") => self.varying(name, data, &q),
            Some("uniform") => self.uniform(name, data, &q),
            None if q.local() => self.variable_list(name, data, q.constant, true, ";"),
            _ => Err(self.unknown("global storage qualifier")),
        }
    }

    fn helper(&mut self, name: &str, data: DataType, q: &Qualifiers) -> Result<()> {
        let known = HELPERS.iter().find(|(known, ..)| *known == name);
        let Some((name, _, rest)) = known.filter(|(name, returned, _)| {
            data == DataType::Vector(*returned)
                && q.local()
                && !q.constant
                && !self.helpers.contains(name)
                && !self.main
        }) else {
            return Err(self.unknown(format_args!("function declaration {name}")));
        };
        for text in rest.split_whitespace() {
            self.require(text)?;
        }
        self.helpers.insert(name);
        Ok(())
    }

    fn varying(&mut self, name: &'a str, data: DataType, q: &Qualifiers) -> Result<()> {
        if q.constant || q.readonly || q.binding.is_some() || q.layout.is_some() {
            return Err(self.unknown("varying qualifier"));
        }
        let DataType::Vector(ty) = data else {
            return Err(self.unknown("varying type"));
        };
        let input = q.storage == Some("in");
        let vertex = self.module.stage == Stage::Vertex;
        let prefix = match (vertex, input) {
            (true, true) => "in_",
            (false, false) => "SV_Target",
            _ => "vs_",
        };
        self.require(";")?;
        if name == "bf_Eye" && self.multiview && input != vertex && q.flat && ty == INT {
            return self.bind(
                name,
                Binding::Value {
                    data,
                    place: Place::Eye,
                    writable: vertex,
                },
            );
        }
        let (semantic, index) = if prefix == "SV_Target" {
            // As the author wrote it, and HLSL does not care about case.
            let suffix = name
                .split_at_checked(prefix.len())
                .filter(|(start, _)| start.eq_ignore_ascii_case(prefix))
                .map(|(_, suffix)| suffix)
                .ok_or_else(|| self.unknown("fragment output name"))?;
            let index = suffix
                .parse()
                .map_err(|_| self.unknown("fragment output index"))?;
            if q.location.is_some_and(|location| location != index) {
                return Err(self.unknown("fragment output location differs from semantic"));
            }
            ("SV_TARGET".to_owned(), index)
        } else {
            let semantic = name
                .strip_prefix(prefix)
                .ok_or_else(|| self.unknown(format_args!("varying name {name}")))?;
            let letters = semantic.trim_end_matches(|c: char| c.is_ascii_digit());
            let index = semantic
                .get(letters.len()..)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| self.unknown(format_args!("varying index {name}")))?;
            if letters.is_empty() {
                return Err(self.bad("empty varying semantic"));
            }
            (letters.to_ascii_uppercase(), index)
        };
        let varying = Varying {
            name: semantic,
            index,
            ty,
            flat: q.flat,
            centroid: q.centroid,
        };
        let list = if input {
            &mut self.module.inputs
        } else {
            &mut self.module.outputs
        };
        if list
            .iter()
            .any(|item| item.name == varying.name && item.index == varying.index)
        {
            return Err(self.bad("duplicate varying semantic"));
        }
        let index = list.len();
        list.push(varying);
        let place = if input {
            Place::Input(index)
        } else {
            Place::Output(index)
        };
        self.bind(
            name,
            Binding::Value {
                data,
                place,
                writable: !input,
            },
        )
    }

    fn uniform(&mut self, name: &'a str, data: DataType, q: &Qualifiers) -> Result<()> {
        if q.constant
            || q.readonly
            || q.interpolation
            || q.centroid
            || q.binding.is_some()
            || q.layout.is_some()
        {
            return Err(self.unknown("uniform qualifier"));
        }
        let count = self.array_size(false)?;
        self.require(";")?;
        if let DataType::Sampler(shape, shadow) = data {
            if count.is_some() {
                return Err(self.unknown("array of samplers"));
            }
            let normalized = if shadow {
                name.strip_prefix("hlslcc_zcmp").unwrap_or(name)
            } else {
                name
            };
            let textures = &mut self.module.textures;
            let index =
                if let Some(index) = textures.iter().position(|item| item.name == normalized) {
                    let item = textures
                        .get_mut(index)
                        .ok_or_else(|| malformed(0, "missing sampler"))?;
                    if item.shape != shape {
                        return Err(self.bad("sampler and depth sampler shapes differ"));
                    }
                    item.shadow |= shadow;
                    index
                } else {
                    let index = textures.len();
                    textures.push(Texture {
                        name: normalized.to_owned(),
                        shape,
                        shadow,
                    });
                    index
                };
            return self.bind(name, Binding::Texture(index, shadow));
        }
        self.declare_uniform(name, data, count)
    }

    fn declare_uniform(&mut self, name: &'a str, data: DataType, count: Option<u32>) -> Result<()> {
        let (uniform_name, data, matrix, array_size) =
            if let Some(base) = name.strip_prefix("hlslcc_mtx4x4") {
                let count = count
                    .filter(|count| count % 4 == 0)
                    .ok_or_else(|| self.bad("matrix row count is not divisible by four"))?;
                if data != DataType::Vector(VEC4) || base.is_empty() {
                    return Err(self.unknown("HLSLcc matrix row type"));
                }
                (base, data, true, if count == 4 { 0 } else { count / 4 })
            } else if data == DataType::Matrix(4) && count.is_none() {
                (name, data, true, 0)
            } else {
                (name, data, false, count.unwrap_or(0))
            };
        let ty = if matrix {
            VEC4
        } else {
            let DataType::Vector(ty) = data else {
                return Err(self.unknown("uniform type"));
            };
            ty
        };
        let uniform = self.module.uniforms.len();
        self.module.uniforms.push(Uniform {
            name: uniform_name.to_owned(),
            scalar: ty.scalar,
            columns: ty.width,
            is_matrix: matrix,
            array_size,
        });
        let binding = if count.is_some() || matrix {
            Binding::UniformArray {
                uniform,
                data,
                matrix,
            }
        } else {
            Binding::Value {
                data,
                place: Place::Uniform { uniform, row: None },
                writable: false,
            }
        };
        self.bind(name, binding)
    }

    fn interface_block(&mut self, name: &'a str, q: &Qualifiers) -> Result<()> {
        if q.constant || q.centroid || q.interpolation || q.location.is_some() {
            return Err(self.unknown("interface block qualifier"));
        }
        if q.storage == Some("uniform") && !q.readonly && q.layout == Some("std140") {
            if name == "UnityStereoGlobals" {
                for member in self.members()? {
                    let binding = if member.name == "unity_StereoWorldSpaceCameraPos"
                        && member.data == DataType::Vector(Type::new(Scalar::Float, 3))
                        && member.size == Some(2)
                    {
                        Binding::StereoPosition
                    } else if member.name == "unity_StereoScaleOffset"
                        && member.data == DataType::Vector(VEC4)
                        && member.size == Some(2)
                    {
                        self.bind(
                            member.name,
                            Binding::Block {
                                block: usize::MAX,
                                rows: 0,
                                fields: BTreeMap::new(),
                            },
                        )?;
                        continue;
                    } else if let Some(base) = member.name.strip_prefix("hlslcc_mtx4x4")
                        && let Some(&matrix) =
                            STEREO_MATRICES.iter().find(|&&matrix| matrix == base)
                        && member.data == DataType::Vector(VEC4)
                        && member.size == Some(8)
                    {
                        Binding::StereoMatrix(matrix)
                    } else {
                        return Err(self.unknown(format_args!("stereo member {}", member.name)));
                    };
                    self.bind(member.name, binding)?;
                }
                return self.require(";");
            }
            if name == "UnityPerDraw" || name == "UnityPerMaterial" {
                for member in self.members()? {
                    if member.name.starts_with("Xhlslcc_UnusedX") {
                        continue;
                    }
                    self.declare_uniform(member.name, member.data, member.size)?;
                }
                return self.require(";");
            }
            let member_type = self.identifier()?;
            let field_name = self.identifier()?;
            let size = self
                .array_size(false)?
                .ok_or_else(|| self.unknown("uniform block member without array"))?;
            self.require(";")?;
            self.require("}")?;
            self.require(";")?;
            let (rows, fields) = if let Some(members) = self.structs.get(member_type) {
                self.std140_fields(members)?
            } else {
                if member_type != "vec4"
                    || (name != "UnityStereoEyeIndices"
                        && field_name
                            .strip_prefix("bf_")
                            .is_none_or(|suffix| suffix != name))
                {
                    return Err(
                        self.unknown(format_args!("uniform block member type {member_type}"))
                    );
                }
                let rows = if name == "UnityStereoEyeIndices" {
                    1
                } else {
                    if size % 2 != 0 {
                        return Err(self.unsized_block());
                    }
                    size / 2
                };
                (rows, BTreeMap::new())
            };
            let block = self.module.blocks.len();
            self.module.blocks.push(Block {
                name: name.to_owned(),
                rows,
                array: field_name.to_owned(),
                members: Vec::new(),
            });
            if fields.is_empty() {
                self.bind(field_name, Binding::FlatBlock { block })
            } else {
                if size != 2 {
                    return Err(self.unsized_block());
                }
                self.bind(
                    field_name,
                    Binding::Block {
                        block,
                        rows,
                        fields,
                    },
                )
            }
        } else if q.storage == Some("buffer") && q.readonly && q.layout == Some("std430") {
            let slot = q
                .binding
                .ok_or_else(|| self.unknown("storage block without binding"))?;
            if !self.buffer_slots.insert(slot) {
                return Err(self.bad("duplicate storage binding"));
            }
            let member_type = self.identifier()?;
            let field_name = self.identifier()?;
            self.require("[")?;
            self.require("]")?;
            self.require(";")?;
            self.require("}")?;
            self.require(";")?;
            let (stride, fields) = if member_type == "uint" {
                (1, BTreeMap::new())
            } else {
                let members = self.structs.get(member_type).ok_or_else(|| {
                    self.unknown(format_args!("storage member type {member_type}"))
                })?;
                self.fields(members, UINT)?
            };
            let buffer = self.module.buffers.len();
            self.module.buffers.push((slot, name.to_owned()));
            self.bind(
                field_name,
                Binding::Words {
                    buffer,
                    fields,
                    stride,
                },
            )
        } else {
            Err(self.unknown(format_args!("interface block {name}")))
        }
    }

    fn unsized_block(&self) -> Error {
        self.unknown("instancing block size other than Unity's two-instance placeholder")
    }

    fn std140_fields(&self, members: &[Member<'a>]) -> Result<(u32, BTreeMap<String, Field>)> {
        let mut words = 0u32;
        let mut fields = BTreeMap::new();
        for member in members {
            let DataType::Vector(ty) = member.data else {
                return Err(self.unknown(format_args!("block field type {:?}", member.data)));
            };
            let width = u32::from(ty.width);
            if let Some(count) = member.size {
                words = words
                    .checked_add(3)
                    .map(|value| value & !3)
                    .ok_or_else(|| limit("block size"))?;
                let field = Field {
                    data: member.data,
                    count: Some(count),
                    offset: words / 4,
                    lane: 0,
                };
                if fields.insert(member.name.to_owned(), field).is_some() {
                    return Err(self.bad("duplicate block field"));
                }
                words = words
                    .checked_add(count.saturating_mul(4))
                    .filter(|size| *size <= 65_536 * 4)
                    .ok_or_else(|| limit("block size"))?;
            } else {
                let align = match width {
                    1 => 1,
                    2 => 2,
                    _ => 4,
                };
                let rem = words % align;
                if rem != 0 {
                    words = words
                        .checked_add(align - rem)
                        .ok_or_else(|| limit("block size"))?;
                }
                let field = Field {
                    data: member.data,
                    count: None,
                    offset: words / 4,
                    lane: (words % 4) as u8,
                };
                if fields.insert(member.name.to_owned(), field).is_some() {
                    return Err(self.bad("duplicate block field"));
                }
                words = words
                    .checked_add(width)
                    .filter(|size| *size <= 65_536 * 4)
                    .ok_or_else(|| limit("block size"))?;
            }
        }
        if words == 0 {
            return Err(self.bad("empty block structure"));
        }
        Ok((words.div_ceil(4), fields))
    }

    fn fields(&self, members: &[Member<'a>], ty: Type) -> Result<(u32, BTreeMap<String, Field>)> {
        let mut offset = 0u32;
        let mut fields = BTreeMap::new();
        for member in members {
            if member.data != DataType::Vector(ty) {
                return Err(self.unknown(format_args!("block field type {:?}", member.data)));
            }
            let field = Field {
                data: member.data,
                count: member.size,
                offset,
                lane: 0,
            };
            if fields.insert(member.name.to_owned(), field).is_some() {
                return Err(self.bad("duplicate block field"));
            }
            offset = offset
                .checked_add(member.size.unwrap_or(1))
                .filter(|size| *size <= 65_536)
                .ok_or_else(|| limit("block size"))?;
        }
        if offset == 0 {
            return Err(self.bad("empty block structure"));
        }
        Ok((offset, fields))
    }

    fn members(&mut self) -> Result<Vec<Member<'a>>> {
        let mut members = Vec::new();
        while !self.eat("}") {
            let q = self.qualifiers()?;
            if !q.local() || q.constant {
                return Err(self.unknown("block member qualifier"));
            }
            let word = self.identifier()?;
            let data = data_type(word)
                .ok_or_else(|| self.unknown(format_args!("block member type {word}")))?;
            let prefix = self.array_size(false)?;
            let name = self.identifier()?;
            let suffix = self.array_size(false)?;
            if prefix.is_some() && suffix.is_some() {
                return Err(self.unknown("multidimensional block array"));
            }
            self.require(";")?;
            members.push(Member {
                name,
                data,
                size: prefix.or(suffix),
            });
        }
        Ok(members)
    }

    fn array_size(&mut self, permit_empty: bool) -> Result<Option<u32>> {
        if !self.eat("[") {
            return Ok(None);
        }
        if permit_empty && self.eat("]") {
            return Ok(Some(0));
        }
        let size = self.constant_int()?;
        self.require("]")?;
        if !(1..=65_536).contains(&size) {
            return Err(limit("array size"));
        }
        Ok(Some(size))
    }

    pub(super) fn is_local_declaration(&self) -> bool {
        self.peek().is_some_and(|text| {
            matches!(text, "const" | "highp" | "mediump" | "lowp")
                || (data_type(text).is_some()
                    && self
                        .tokens
                        .get(1)
                        .is_some_and(|next| next.kind == Kind::Word))
        })
    }

    pub(super) fn local(&mut self, end: &str) -> Result<()> {
        let q = self.qualifiers()?;
        if !q.local() {
            return Err(self.unknown("local qualifier"));
        }
        let word = self.identifier()?;
        let data =
            data_type(word).ok_or_else(|| self.unknown(format_args!("local type {word}")))?;
        let name = self.identifier()?;
        self.variable_list(name, data, q.constant, false, end)
    }

    fn variable_list(
        &mut self,
        mut name: &'a str,
        data: DataType,
        constant: bool,
        global: bool,
        end: &str,
    ) -> Result<()> {
        loop {
            if let Some(size) = self.array_size(false)? {
                if global
                    && name == "bf_icb"
                    && constant
                    && data == DataType::Vector(Type::new(Scalar::Uint, 4))
                {
                    self.immediates(size)?;
                    self.bind(name, Binding::Immediates)?;
                } else if !constant && matches!(data, DataType::Vector(ty) if ty.width == 4) {
                    let register = self.temp;
                    self.temp += 1;
                    self.module.indexable.push((register, size));
                    self.bind(name, Binding::Indexable(register, data))?;
                } else {
                    return Err(self.unknown("local or global array type"));
                }
            } else {
                let initial = if self.eat("=") {
                    Some(self.expression()?)
                } else {
                    None
                };
                if let Some(value) = initial.as_ref()
                    && value.ty() != data
                    && !expression::implicit_conversion(value.ty(), data)
                {
                    return Err(self.bad(format_args!(
                        "initializer type {:?} for {data:?}",
                        value.ty()
                    )));
                }
                if constant {
                    let value = initial.ok_or_else(|| self.bad("missing const initializer"))?;
                    let expr = value.expr(self.line())?;
                    if !expression::constant(&expr) {
                        return Err(self.unknown("nonconstant const initializer"));
                    }
                    let ty = data.ir().ok_or_else(|| self.unknown("const type"))?;
                    let expr = if ty.scalar == expr.ty.scalar {
                        expr
                    } else {
                        expr.convert(ty.scalar)
                    };
                    self.bind(
                        name,
                        Binding::Constant(Value::numeric(expr, matches!(data, DataType::Bool(_)))),
                    )?;
                } else {
                    let place = self.temp(data)?;
                    if global && name == "bf_position" && data == DataType::Vector(VEC4) {
                        self.position_temp = Some(place.clone());
                    }
                    if let Some(value) = initial {
                        let ty = data.ir().ok_or_else(|| self.unknown("variable type"))?;
                        self.assign(place.clone(), (0..ty.width).collect(), data, value)?;
                    }
                    self.bind(
                        name,
                        Binding::Value {
                            data,
                            place,
                            writable: true,
                        },
                    )?;
                }
            }
            if !self.eat(",") {
                break;
            }
            name = self.identifier()?;
        }
        self.require(end)
    }

    fn immediates(&mut self, count: u32) -> Result<()> {
        self.require("=")?;
        self.require("uvec4")?;
        self.require("[")?;
        if self.constant_int()? != count {
            return Err(self.bad("immediate buffer constructor size"));
        }
        self.require("]")?;
        self.require("(")?;
        for index in 0..count {
            if index != 0 {
                self.require(",")?;
            }
            let expr = self.expression()?.expr(self.line())?;
            if expr.ty != Type::new(Scalar::Uint, 4) {
                return Err(self.bad("expected uvec4 immediate"));
            }
            let mut row = [0; 4];
            for (component, value) in row.iter_mut().enumerate() {
                *value = expression::constant_int(&expr.clone().swizzle(&[component as u8]))
                    .ok_or_else(|| self.bad("nonconstant immediate"))?;
            }
            self.module.immediates.push(row);
        }
        self.require(")")
    }

    pub(super) fn constant_int(&mut self) -> Result<u32> {
        let expr = self.expression()?.expr(self.line())?;
        if let ExprKind::Literal(words) = &expr.kind
            && expr.ty.scalar != Scalar::Float
            && expr.width() == 1
            && let Some(value) = words.first()
        {
            return Ok(*value);
        }
        expression::constant_int(&expr).ok_or_else(|| self.unknown("expected a constant integer"))
    }
}
