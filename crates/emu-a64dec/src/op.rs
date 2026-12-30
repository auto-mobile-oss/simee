//! One name per operation: the mnemonic without aliases, in the architecture's spelling but for the case.

macro_rules! ops {
    ($($name:ident)*) => {
        /// An operation. `2` forms (SADDL2) are the same operation with `q`; MOV, CMP, LSL and other aliases
        /// are the operation they stand for. A few are named apart where the manual has one mnemonic for
        /// operands of another kind: [`Op::Ldrs`] (LDRSB, LDRSH and LDRSW by its `size`), [`Op::MsrImm`],
        /// [`Op::DupScalar`], [`Op::DupGeneral`], [`Op::InsGeneral`], [`Op::InsElement`],
        /// [`Op::FmovToGeneral`] and [`Op::FmovFromGeneral`].
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Op {
            $($name,)*
        }

        impl Op {
            /// The variant's name, `Sshll`.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Op::$name => stringify!($name),)*
                }
            }
        }
    };
}

ops! {
    Abs Adc Adcs Add Addhn Addp Adds Addv Adr Adrp Aesd Aese Aesimc Aesmc And Ands Asrv Autda Autdb Autdza Autdzb Autia Autia1716 Autiasp
    Autiaz Autib Autib1716 Autibsp Autibz Autiza Autizb Axflag B Bcax Bcond Bfcvt Bfcvtn Bfdot Bfm Bfmlalb Bfmlalt Bfmmla Bic Bics Bif Bit
    Bl Blr Blraa Blraaz Blrab Blrabz Br Braa Braaz Brab Brabz Brk Bsl Bti Cas Casp Cbnz Cbz Ccmn Ccmp Cfinv Clrex Cls Clz Cmeq Cmge Cmgt
    Cmhi Cmhs Cmle Cmlt Cmtst Cnt Crc32b Crc32cb Crc32ch Crc32cw Crc32cx Crc32h Crc32w Crc32x Csdb Csel Csinc Csinv Csneg Dcps1 Dcps2
    Dcps3 Dmb Drps Dsb Dup DupGeneral DupScalar Eon Eor Eor3 Eret Eretaa Eretab Esb Ext Extr Fabd Fabs Facge Facgt Fadd Faddp Fcadd Fccmp
    Fccmpe Fcmeq Fcmge Fcmgt Fcmla Fcmle Fcmlt Fcmp Fcmpe Fcsel Fcvt Fcvtas Fcvtau Fcvtl Fcvtms Fcvtmu Fcvtn Fcvtns Fcvtnu Fcvtps Fcvtpu
    Fcvtxn Fcvtzs Fcvtzu Fdiv Fjcvtzs Fmadd Fmax Fmaxnm Fmaxnmp Fmaxnmv Fmaxp Fmaxv Fmin Fminnm Fminnmp Fminnmv Fminp Fminv Fmla Fmlal
    Fmlal2 Fmls Fmlsl Fmlsl2 Fmov FmovFromGeneral FmovToGeneral Fmsub Fmul Fmulx Fneg Fnmadd Fnmsub Fnmul Frecpe Frecps Frecpx Frint32x
    Frint32z Frint64x Frint64z Frinta Frinti Frintm Frintn Frintp Frintx Frintz Frsqrte Frsqrts Fsqrt Fsub Hint Hlt Hvc InsElement
    InsGeneral Isb Ld1 Ld1r Ld2 Ld2r Ld3 Ld3r Ld4 Ld4r Ldadd Ldapr Ldapur Ldapurs Ldar Ldaxp Ldaxr Ldclr Ldeor Ldlar Ldnp Ldp Ldpsw Ldr
    Ldraa Ldrab Ldrs Ldrsw Ldset Ldsmax Ldsmin Ldtr Ldtrs Ldumax Ldumin Ldur Ldurs Ldxp Ldxr Lslv Lsrv Madd Mla Mls Movi Movk Movn Movz
    Mrs Msr MsrImm Msub Mul Mvni Neg Nop Not Orn Orr Pacda Pacdb Pacdza Pacdzb Pacga Pacia Pacia1716 Paciasp Paciaz Pacib Pacib1716
    Pacibsp Pacibz Paciza Pacizb Pmul Pmull Prfm Prfum Raddhn Rax1 Rbit Ret Retaa Retab Rev Rev16 Rev32 Rev64 Rmif Rorv Rshrn Rsubhn Saba
    Sabal Sabd Sabdl Sadalp Saddl Saddlp Saddlv Saddw Sb Sbc Sbcs Sbfm Scvtf Sdiv Sdot Setf16 Setf8 Sev Sevl Sha1c Sha1h Sha1m Sha1p
    Sha1su0 Sha1su1 Sha256h Sha256h2 Sha256su0 Sha256su1 Sha512h Sha512h2 Sha512su0 Sha512su1 Shadd Shl Shll Shrn Shsub Sli Sm3partw1
    Sm3partw2 Sm3ss1 Sm3tt1a Sm3tt1b Sm3tt2a Sm3tt2b Sm4e Sm4ekey Smaddl Smax Smaxp Smaxv Smc Smin Sminp Sminv Smlal Smlsl Smmla Smov
    Smsubl Smulh Smull Sqabs Sqadd Sqdmlal Sqdmlsl Sqdmulh Sqdmull Sqneg Sqrdmlah Sqrdmlsh Sqrdmulh Sqrshl Sqrshrn Sqrshrun Sqshl Sqshlu
    Sqshrn Sqshrun Sqsub Sqxtn Sqxtun Srhadd Sri Srshl Srshr Srsra Sshl Sshll Sshr Ssra Ssubl Ssubw St1 St2 St3 St4 Stllr Stlr Stlur Stlxp
    Stlxr Stnp Stp Str Sttr Stur Stxp Stxr Sub Subhn Subs Sudot Suqadd Svc Swp Sys Sysl Tbl Tbnz Tbx Tbz Trn1 Trn2 Uaba Uabal Uabd Uabdl
    Uadalp Uaddl Uaddlp Uaddlv Uaddw Ubfm Ucvtf Udf Udiv Udot Uhadd Uhsub Umaddl Umax Umaxp Umaxv Umin Uminp Uminv Umlal Umlsl Ummla Umov
    Umsubl Umulh Umull Uqadd Uqrshl Uqrshrn Uqshl Uqshrn Uqsub Uqxtn Urecpe Urhadd Urshl Urshr Ursqrte Ursra Usdot Ushl Ushll Ushr Usmmla
    Usqadd Usra Usubl Usubw Uzp1 Uzp2 Wfe Wfi Xaflag Xar Xpacd Xpaci Xpaclri Xtn Yield Zip1 Zip2
}
