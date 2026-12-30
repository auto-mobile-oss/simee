//! Which extension of the architecture each instruction belongs to, for who decides what to offer a
//! guest.

use crate::{Args, Insn, Op, Size};

/// An extension, by what an ID register says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    /// Armv8.0 general and system instructions.
    Base,
    /// Armv8.0 floating point and Advanced SIMD.
    Simd,
    /// Half precision arithmetic (FEAT_FP16).
    Fp16,
    Crc32,
    Aes,
    Pmull,
    Sha1,
    Sha256,
    Sha512,
    Sha3,
    Sm3,
    Sm4,
    /// Atomics (FEAT_LSE).
    Lse,
    /// SQRDMLAH and SQRDMLSH.
    Rdm,
    /// LDLAR and STLLR (FEAT_LOR).
    Lor,
    DotProd,
    /// FMLAL and FMLSL (FEAT_FHM).
    Fhm,
    /// FCMLA and FCADD.
    Fcma,
    Jscvt,
    Frintts,
    FlagM,
    FlagM2,
    /// LDAPR (FEAT_LRCPC).
    Lrcpc,
    /// LDAPUR and STLUR (FEAT_LRCPC2).
    Lrcpc2,
    I8mm,
    Bf16,
    /// Pointer authentication outside the hint space; the hints are [`Feature::Base`], NOPs without it.
    PAuth,
    Sb,
}

pub(crate) fn of(insn: &Insn) -> Feature {
    use Op::*;
    let (size, scalar_fp) = match insn.args {
        Args::Fp { size, .. }
        | Args::FpCompare { size, .. }
        | Args::FpCondCompare { size, .. }
        | Args::FpSelect { size, .. }
        | Args::FpImm { size, .. }
        | Args::FpInt { size, .. } => (Some(size), true),
        Args::Vec { size, .. } | Args::VecImm { size, .. } | Args::VecElem { size, .. } => (Some(size), false),
        _ => (None, false),
    };
    match insn.op {
        Crc32b | Crc32h | Crc32w | Crc32x | Crc32cb | Crc32ch | Crc32cw | Crc32cx => Feature::Crc32,
        Aese | Aesd | Aesmc | Aesimc => Feature::Aes,
        Pmull if size == Some(Size::D) => Feature::Pmull,
        Sha1c | Sha1p | Sha1m | Sha1h | Sha1su0 | Sha1su1 => Feature::Sha1,
        Sha256h | Sha256h2 | Sha256su0 | Sha256su1 => Feature::Sha256,
        Sha512h | Sha512h2 | Sha512su0 | Sha512su1 => Feature::Sha512,
        Eor3 | Bcax | Rax1 | Xar => Feature::Sha3,
        Sm3ss1 | Sm3tt1a | Sm3tt1b | Sm3tt2a | Sm3tt2b | Sm3partw1 | Sm3partw2 => Feature::Sm3,
        Sm4e | Sm4ekey => Feature::Sm4,
        Ldadd | Ldclr | Ldeor | Ldset | Ldsmax | Ldsmin | Ldumax | Ldumin | Swp | Cas | Casp => Feature::Lse,
        Sqrdmlah | Sqrdmlsh => Feature::Rdm,
        Ldlar | Stllr => Feature::Lor,
        Sdot | Udot => Feature::DotProd,
        Fmlal | Fmlsl | Fmlal2 | Fmlsl2 => Feature::Fhm,
        Fcmla | Fcadd => Feature::Fcma,
        Fjcvtzs => Feature::Jscvt,
        Frint32z | Frint32x | Frint64z | Frint64x => Feature::Frintts,
        Cfinv | Rmif | Setf8 | Setf16 => Feature::FlagM,
        Axflag | Xaflag => Feature::FlagM2,
        Ldapr => Feature::Lrcpc,
        Ldapur | Ldapurs | Stlur => Feature::Lrcpc2,
        Smmla | Ummla | Usmmla | Usdot | Sudot => Feature::I8mm,
        Bfcvt | Bfcvtn | Bfdot | Bfmmla | Bfmlalb | Bfmlalt => Feature::Bf16,
        Braa | Brab | Braaz | Brabz | Blraa | Blrab | Blraaz | Blrabz | Retaa | Retab | Eretaa | Eretab | Ldraa | Ldrab | Pacia | Pacib
        | Pacda | Pacdb | Autia | Autib | Autda | Autdb | Paciza | Pacizb | Pacdza | Pacdzb | Autiza | Autizb | Autdza | Autdzb | Xpaci
        | Xpacd | Pacga => Feature::PAuth,
        Sb => Feature::Sb,
        // Half precision arithmetic; conversions to and from it are Armv8.0.
        Fcvt | Fcvtn | Fcvtl => Feature::Simd,
        _ if size == Some(Size::H) && is_float(insn.op) => Feature::Fp16,
        _ if size.is_some() || scalar_fp => Feature::Simd,
        _ => match insn.args {
            Args::Mem { vector: true, .. } | Args::Pair { vector: true, .. } | Args::Structure { .. } | Args::Lane { .. } => Feature::Simd,
            _ => Feature::Base,
        },
    }
}

/// The floating point operations that have a half precision form.
fn is_float(op: Op) -> bool {
    let name = op.name().as_bytes();
    name.first() == Some(&b'F') || matches!(op, Op::Scvtf | Op::Ucvtf)
}
