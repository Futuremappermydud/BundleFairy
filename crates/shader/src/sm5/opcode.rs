//! Instruction opcodes that take ordinary operands.
//!
//! Values and names come from `D3D12TokenizedProgramFormat.hpp` in Microsoft's
//! DirectX-Headers (MIT). Declarations and custom data are separate types.

use std::fmt;

macro_rules! opcodes {
    ($($variant:ident = $value:literal, $name:literal, $destinations:literal, $sources:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Opcode {
            $($variant = $value,)*
        }

        impl Opcode {
            pub(super) fn from_token(value: u32) -> Option<Self> {
                match value {
                    $($value => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// The mnemonic used in Direct3D assembly text.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// How many leading operands name what the instruction writes. For
            /// stores and atomics this includes the memory being changed.
            pub fn destinations(self) -> usize {
                match self {
                    $(Self::$variant => $destinations,)*
                }
            }

            /// How many operands follow the destinations.
            pub fn sources(self) -> usize {
                match self {
                    $(Self::$variant => $sources,)*
                }
            }
        }
    };
}

opcodes! {
    Add = 0, "add", 1, 2;
    And = 1, "and", 1, 2;
    Break = 2, "break", 0, 0;
    Breakc = 3, "breakc", 0, 1;
    Call = 4, "call", 0, 1;
    Callc = 5, "callc", 0, 2;
    Case = 6, "case", 0, 1;
    Continue = 7, "continue", 0, 0;
    Continuec = 8, "continuec", 0, 1;
    Cut = 9, "cut", 0, 0;
    Default = 10, "default", 0, 0;
    DerivRtx = 11, "deriv_rtx", 1, 1;
    DerivRty = 12, "deriv_rty", 1, 1;
    Discard = 13, "discard", 0, 1;
    Div = 14, "div", 1, 2;
    Dp2 = 15, "dp2", 1, 2;
    Dp3 = 16, "dp3", 1, 2;
    Dp4 = 17, "dp4", 1, 2;
    Else = 18, "else", 0, 0;
    Emit = 19, "emit", 0, 0;
    Emitthencut = 20, "emit_then_cut", 0, 0;
    Endif = 21, "endif", 0, 0;
    Endloop = 22, "endloop", 0, 0;
    Endswitch = 23, "endswitch", 0, 0;
    Eq = 24, "eq", 1, 2;
    Exp = 25, "exp", 1, 1;
    Frc = 26, "frc", 1, 1;
    Ftoi = 27, "ftoi", 1, 1;
    Ftou = 28, "ftou", 1, 1;
    Ge = 29, "ge", 1, 2;
    Iadd = 30, "iadd", 1, 2;
    If = 31, "if", 0, 1;
    Ieq = 32, "ieq", 1, 2;
    Ige = 33, "ige", 1, 2;
    Ilt = 34, "ilt", 1, 2;
    Imad = 35, "imad", 1, 3;
    Imax = 36, "imax", 1, 2;
    Imin = 37, "imin", 1, 2;
    Imul = 38, "imul", 2, 2;
    Ine = 39, "ine", 1, 2;
    Ineg = 40, "ineg", 1, 1;
    Ishl = 41, "ishl", 1, 2;
    Ishr = 42, "ishr", 1, 2;
    Itof = 43, "itof", 1, 1;
    Label = 44, "label", 0, 1;
    Ld = 45, "ld", 1, 2;
    LdMs = 46, "ldms", 1, 3;
    Log = 47, "log", 1, 1;
    Loop = 48, "loop", 0, 0;
    Lt = 49, "lt", 1, 2;
    Mad = 50, "mad", 1, 3;
    Min = 51, "min", 1, 2;
    Max = 52, "max", 1, 2;
    Mov = 54, "mov", 1, 1;
    Movc = 55, "movc", 1, 3;
    Mul = 56, "mul", 1, 2;
    Ne = 57, "ne", 1, 2;
    Nop = 58, "nop", 0, 0;
    Not = 59, "not", 1, 1;
    Or = 60, "or", 1, 2;
    Resinfo = 61, "resinfo", 1, 2;
    Ret = 62, "ret", 0, 0;
    Retc = 63, "retc", 0, 1;
    RoundNe = 64, "round_ne", 1, 1;
    RoundNi = 65, "round_ni", 1, 1;
    RoundPi = 66, "round_pi", 1, 1;
    RoundZ = 67, "round_z", 1, 1;
    Rsq = 68, "rsq", 1, 1;
    Sample = 69, "sample", 1, 3;
    SampleC = 70, "sample_c", 1, 4;
    SampleCLz = 71, "sample_c_lz", 1, 4;
    SampleL = 72, "sample_l", 1, 4;
    SampleD = 73, "sample_d", 1, 5;
    SampleB = 74, "sample_b", 1, 4;
    Sqrt = 75, "sqrt", 1, 1;
    Switch = 76, "switch", 0, 1;
    Sincos = 77, "sincos", 2, 1;
    Udiv = 78, "udiv", 2, 2;
    Ult = 79, "ult", 1, 2;
    Uge = 80, "uge", 1, 2;
    Umul = 81, "umul", 2, 2;
    Umad = 82, "umad", 1, 3;
    Umax = 83, "umax", 1, 2;
    Umin = 84, "umin", 1, 2;
    Ushr = 85, "ushr", 1, 2;
    Utof = 86, "utof", 1, 1;
    Xor = 87, "xor", 1, 2;
    Lod = 108, "lod", 1, 3;
    Gather4 = 109, "gather4", 1, 3;
    SamplePos = 110, "samplepos", 1, 2;
    SampleInfo = 111, "sampleinfo", 1, 1;
    HsDecls = 113, "hs_decls", 0, 0;
    HsControlPointPhase = 114, "hs_control_point_phase", 0, 0;
    HsForkPhase = 115, "hs_fork_phase", 0, 0;
    HsJoinPhase = 116, "hs_join_phase", 0, 0;
    EmitStream = 117, "emit_stream", 0, 1;
    CutStream = 118, "cut_stream", 0, 1;
    EmitthencutStream = 119, "emit_then_cut_stream", 0, 1;
    Bufinfo = 121, "bufinfo", 1, 1;
    DerivRtxCoarse = 122, "deriv_rtx_coarse", 1, 1;
    DerivRtxFine = 123, "deriv_rtx_fine", 1, 1;
    DerivRtyCoarse = 124, "deriv_rty_coarse", 1, 1;
    DerivRtyFine = 125, "deriv_rty_fine", 1, 1;
    Gather4C = 126, "gather4_c", 1, 4;
    Gather4Po = 127, "gather4_po", 1, 4;
    Gather4PoC = 128, "gather4_po_c", 1, 5;
    Rcp = 129, "rcp", 1, 1;
    F32tof16 = 130, "f32tof16", 1, 1;
    F16tof32 = 131, "f16tof32", 1, 1;
    Uaddc = 132, "uaddc", 2, 2;
    Usubb = 133, "usubb", 2, 2;
    Countbits = 134, "countbits", 1, 1;
    FirstbitHi = 135, "firstbit_hi", 1, 1;
    FirstbitLo = 136, "firstbit_lo", 1, 1;
    FirstbitShi = 137, "firstbit_shi", 1, 1;
    Ubfe = 138, "ubfe", 1, 3;
    Ibfe = 139, "ibfe", 1, 3;
    Bfi = 140, "bfi", 1, 4;
    Bfrev = 141, "bfrev", 1, 1;
    Swapc = 142, "swapc", 2, 3;
    LdUavTyped = 163, "ld_uav_typed", 1, 2;
    StoreUavTyped = 164, "store_uav_typed", 1, 2;
    LdRaw = 165, "ld_raw", 1, 2;
    StoreRaw = 166, "store_raw", 1, 2;
    LdStructured = 167, "ld_structured", 1, 3;
    StoreStructured = 168, "store_structured", 1, 3;
    AtomicAnd = 169, "atomic_and", 1, 2;
    AtomicOr = 170, "atomic_or", 1, 2;
    AtomicXor = 171, "atomic_xor", 1, 2;
    AtomicCmpStore = 172, "atomic_cmp_store", 1, 3;
    AtomicIadd = 173, "atomic_iadd", 1, 2;
    AtomicImax = 174, "atomic_imax", 1, 2;
    AtomicImin = 175, "atomic_imin", 1, 2;
    AtomicUmax = 176, "atomic_umax", 1, 2;
    AtomicUmin = 177, "atomic_umin", 1, 2;
    ImmAtomicAlloc = 178, "imm_atomic_alloc", 1, 1;
    ImmAtomicConsume = 179, "imm_atomic_consume", 1, 1;
    ImmAtomicIadd = 180, "imm_atomic_iadd", 2, 2;
    ImmAtomicAnd = 181, "imm_atomic_and", 2, 2;
    ImmAtomicOr = 182, "imm_atomic_or", 2, 2;
    ImmAtomicXor = 183, "imm_atomic_xor", 2, 2;
    ImmAtomicExch = 184, "imm_atomic_exch", 2, 2;
    ImmAtomicCmpExch = 185, "imm_atomic_cmp_exch", 2, 3;
    ImmAtomicImax = 186, "imm_atomic_imax", 2, 2;
    ImmAtomicImin = 187, "imm_atomic_imin", 2, 2;
    ImmAtomicUmax = 188, "imm_atomic_umax", 2, 2;
    ImmAtomicUmin = 189, "imm_atomic_umin", 2, 2;
    Sync = 190, "sync", 0, 0;
    Dadd = 191, "dadd", 1, 2;
    Dmax = 192, "dmax", 1, 2;
    Dmin = 193, "dmin", 1, 2;
    Dmul = 194, "dmul", 1, 2;
    Deq = 195, "deq", 1, 2;
    Dge = 196, "dge", 1, 2;
    Dlt = 197, "dlt", 1, 2;
    Dne = 198, "dne", 1, 2;
    Dmov = 199, "dmov", 1, 1;
    Dmovc = 200, "dmovc", 1, 3;
    Dtof = 201, "dtof", 1, 1;
    Ftod = 202, "ftod", 1, 1;
    EvalSnapped = 203, "eval_snapped", 1, 2;
    EvalSampleIndex = 204, "eval_sample_index", 1, 2;
    EvalCentroid = 205, "eval_centroid", 1, 1;
    Abort = 207, "abort", 0, 0;
    DebugBreak = 208, "debug_break", 0, 0;
    Ddiv = 210, "ddiv", 1, 2;
    Dfma = 211, "dfma", 1, 3;
    Drcp = 212, "drcp", 1, 1;
    Msad = 213, "msad", 1, 3;
    Dtoi = 214, "dtoi", 1, 1;
    Dtou = 215, "dtou", 1, 1;
    Itod = 216, "itod", 1, 1;
    Utod = 217, "utod", 1, 1;
}

impl Opcode {
    /// True if the instruction tests its first operand against zero.
    pub fn is_conditional(self) -> bool {
        matches!(
            self,
            Self::Breakc | Self::Callc | Self::Continuec | Self::Discard | Self::If | Self::Retc
        )
    }
}

impl fmt::Display for Opcode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
