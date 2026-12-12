use serde::{Deserialize, Serialize};

/// ARMv7-M / ARMv8-M System Control Block (SCB) Interrupt Control and State Register.
pub const SCB_ICSR_ADDR: u64 = 0xE000_ED04;
/// SCB System Handler Control and State Register.
pub const SCB_SHCSR_ADDR: u64 = 0xE000_ED24;
/// SCB Configurable Fault Status Register (`UFSR[31:16] | BFSR[15:8] | MMFSR[7:0]`).
pub const SCB_CFSR_ADDR: u64 = 0xE000_ED28;
/// SCB HardFault Status Register.
pub const SCB_HFSR_ADDR: u64 = 0xE000_ED2C;
/// SCB MemManage Fault Address Register (valid only when `CFSR.MMARVALID` bit 7 == 1).
pub const SCB_MMFAR_ADDR: u64 = 0xE000_ED34;
/// SCB BusFault Address Register (valid only when `CFSR.BFARVALID` bit 15 == 1).
pub const SCB_BFAR_ADDR: u64 = 0xE000_ED38;

pub const CFSR_MMARVALID_BIT: u32 = 1 << 7;
pub const CFSR_BFARVALID_BIT: u32 = 1 << 15;

/// Active Cortex-M fault exception vector identified from `xPSR.IPSR` or `ICSR.VECTACTIVE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CortexExceptionKind {
    HardFault,
    MemManage,
    BusFault,
    UsageFault,
    SecureFault,
    Other(u16),
}

impl CortexExceptionKind {
    pub const fn from_vector_number(vec_num: u16) -> Option<Self> {
        match vec_num {
            0 => None,
            3 => Some(Self::HardFault),
            4 => Some(Self::MemManage),
            5 => Some(Self::BusFault),
            6 => Some(Self::UsageFault),
            7 => Some(Self::SecureFault),
            other => Some(Self::Other(other)),
        }
    }

    pub const fn is_fault_vector(self) -> bool {
        matches!(
            self,
            Self::HardFault
                | Self::MemManage
                | Self::BusFault
                | Self::UsageFault
                | Self::SecureFault
        )
    }

    pub fn label(self) -> String {
        match self {
            Self::HardFault => crate::tr!("core.fault.exc_hard_fault").to_owned(),
            Self::MemManage => crate::tr!("core.fault.exc_mem_manage").to_owned(),
            Self::BusFault => crate::tr!("core.fault.exc_bus_fault").to_owned(),
            Self::UsageFault => crate::tr!("core.fault.exc_usage_fault").to_owned(),
            Self::SecureFault => crate::tr!("core.fault.exc_secure_fault").to_owned(),
            Self::Other(number) => crate::tr!("core.fault.exc_other", number = number),
        }
    }
}

/// Which Cortex-M stack pointer holds the hardware-pushed 8-word exception frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExceptionStackKind {
    Msp,
    Psp,
}

impl ExceptionStackKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Msp => crate::tr!("core.fault.stack_msp"),
            Self::Psp => crate::tr!("core.fault.stack_psp"),
        }
    }
}

/// Decoded Cortex-M `EXC_RETURN` magic link register value (`0xFFFF_FFxx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcReturnInfo {
    pub raw: u32,
    pub uses_psp: bool,
    pub thread_mode: bool,
    pub extended_fpu_frame: bool,
}

impl ExcReturnInfo {
    pub const fn parse(lr: u32) -> Option<Self> {
        // ARMv6-M / ARMv7-M EXC_RETURN: 0xFFFF_FFE1..0xFFFF_FFFD (bits [31:5] == all 1s, bit 0 == 1)
        // ARMv8-M EXC_RETURN: 0xFF00_0000 prefix with bits [31:7] == all 1s (0xFFFF_FF80..0xFFFF_FFFF)
        let is_v7m = (lr & 0xFFFF_FFE0) == 0xFFFF_FFE0 && (lr & 1) == 1;
        let is_v8m = (lr & 0xFFFF_FF80) == 0xFFFF_FF80;
        if !is_v7m && !is_v8m {
            return None;
        }
        Some(Self {
            raw: lr,
            uses_psp: (lr & (1 << 2)) != 0,
            thread_mode: (lr & (1 << 3)) != 0,
            extended_fpu_frame: (lr & (1 << 4)) == 0,
        })
    }

    pub const fn stack_kind(self) -> ExceptionStackKind {
        if self.uses_psp {
            ExceptionStackKind::Psp
        } else {
            ExceptionStackKind::Msp
        }
    }
}

/// Reliability classification of the stacked `PC` for source navigation (per Plan v0.1 §17.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FaultPcPrecision {
    ExactFaultingInstruction,
    ApproximateAsynchronous,
    UnknownOrStackingFailure,
}

impl FaultPcPrecision {
    pub fn label(self) -> &'static str {
        match self {
            Self::ExactFaultingInstruction => crate::tr!("core.fault.precision_exact"),
            Self::ApproximateAsynchronous => crate::tr!("core.fault.precision_imprecise"),
            Self::UnknownOrStackingFailure => crate::tr!("core.fault.precision_stacking"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FaultFlagCategory {
    HardFault,
    MemManage,
    BusFault,
    UsageFault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FaultCauseId {
    HfsrVectTbl,
    HfsrForced,
    HfsrDebugEvt,
    MmfsrIaccViol,
    MmfsrDaccViol,
    MmfsrMunstkErr,
    MmfsrMstkErr,
    MmfsrMlspErr,
    BfsrIbusErr,
    BfsrPrecisErr,
    BfsrImprecisErr,
    BfsrUnstkErr,
    BfsrStkErr,
    BfsrLspErr,
    UfsrUndefInstr,
    UfsrInvState,
    UfsrInvPc,
    UfsrNoCp,
    UfsrStkOf,
    UfsrUnaligned,
    UfsrDivByZero,
}

impl FaultCauseId {
    pub const fn code(self) -> &'static str {
        match self {
            Self::HfsrVectTbl => "HFSR.VECTTBL",
            Self::HfsrForced => "HFSR.FORCED",
            Self::HfsrDebugEvt => "HFSR.DEBUGEVT",
            Self::MmfsrIaccViol => "MMFSR.IACCVIOL",
            Self::MmfsrDaccViol => "MMFSR.DACCVIOL",
            Self::MmfsrMunstkErr => "MMFSR.MUNSTKERR",
            Self::MmfsrMstkErr => "MMFSR.MSTKERR",
            Self::MmfsrMlspErr => "MMFSR.MLSPERR",
            Self::BfsrIbusErr => "BFSR.IBUSERR",
            Self::BfsrPrecisErr => "BFSR.PRECISERR",
            Self::BfsrImprecisErr => "BFSR.IMPRECISERR",
            Self::BfsrUnstkErr => "BFSR.UNSTKERR",
            Self::BfsrStkErr => "BFSR.STKERR",
            Self::BfsrLspErr => "BFSR.LSPERR",
            Self::UfsrUndefInstr => "UFSR.UNDEFINSTR",
            Self::UfsrInvState => "UFSR.INVSTATE",
            Self::UfsrInvPc => "UFSR.INVPC",
            Self::UfsrNoCp => "UFSR.NOCP",
            Self::UfsrStkOf => "UFSR.STKOF",
            Self::UfsrUnaligned => "UFSR.UNALIGNED",
            Self::UfsrDivByZero => "UFSR.DIVBYZERO",
        }
    }

    pub const fn category(self) -> FaultFlagCategory {
        match self {
            Self::HfsrVectTbl | Self::HfsrForced | Self::HfsrDebugEvt => {
                FaultFlagCategory::HardFault
            }
            Self::MmfsrIaccViol
            | Self::MmfsrDaccViol
            | Self::MmfsrMunstkErr
            | Self::MmfsrMstkErr
            | Self::MmfsrMlspErr => FaultFlagCategory::MemManage,
            Self::BfsrIbusErr
            | Self::BfsrPrecisErr
            | Self::BfsrImprecisErr
            | Self::BfsrUnstkErr
            | Self::BfsrStkErr
            | Self::BfsrLspErr => FaultFlagCategory::BusFault,
            Self::UfsrUndefInstr
            | Self::UfsrInvState
            | Self::UfsrInvPc
            | Self::UfsrNoCp
            | Self::UfsrStkOf
            | Self::UfsrUnaligned
            | Self::UfsrDivByZero => FaultFlagCategory::UsageFault,
        }
    }

    pub const fn is_stacking_failure(self) -> bool {
        matches!(
            self,
            Self::MmfsrMstkErr
                | Self::MmfsrMunstkErr
                | Self::BfsrStkErr
                | Self::BfsrUnstkErr
                | Self::UfsrStkOf
        )
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::HfsrVectTbl => crate::tr!("core.fault.flag_hfsr_vecttbl_summary"),
            Self::HfsrForced => crate::tr!("core.fault.flag_hfsr_forced_summary"),
            Self::HfsrDebugEvt => crate::tr!("core.fault.flag_hfsr_debugevt_summary"),
            Self::MmfsrIaccViol => crate::tr!("core.fault.flag_mmfsr_iaccviol_summary"),
            Self::MmfsrDaccViol => crate::tr!("core.fault.flag_mmfsr_daccviol_summary"),
            Self::MmfsrMunstkErr => crate::tr!("core.fault.flag_mmfsr_munstkerr_summary"),
            Self::MmfsrMstkErr => crate::tr!("core.fault.flag_mmfsr_mstkerr_summary"),
            Self::MmfsrMlspErr => crate::tr!("core.fault.flag_mmfsr_mlsperr_summary"),
            Self::BfsrIbusErr => crate::tr!("core.fault.flag_bfsr_ibuserr_summary"),
            Self::BfsrPrecisErr => crate::tr!("core.fault.flag_bfsr_preciserr_summary"),
            Self::BfsrImprecisErr => crate::tr!("core.fault.flag_bfsr_impreciserr_summary"),
            Self::BfsrUnstkErr => crate::tr!("core.fault.flag_bfsr_unstkerr_summary"),
            Self::BfsrStkErr => crate::tr!("core.fault.flag_bfsr_stkerr_summary"),
            Self::BfsrLspErr => crate::tr!("core.fault.flag_bfsr_lsperr_summary"),
            Self::UfsrUndefInstr => crate::tr!("core.fault.flag_ufsr_undefinstr_summary"),
            Self::UfsrInvState => crate::tr!("core.fault.flag_ufsr_invstate_summary"),
            Self::UfsrInvPc => crate::tr!("core.fault.flag_ufsr_invpc_summary"),
            Self::UfsrNoCp => crate::tr!("core.fault.flag_ufsr_nocp_summary"),
            Self::UfsrStkOf => crate::tr!("core.fault.flag_ufsr_stkof_summary"),
            Self::UfsrUnaligned => crate::tr!("core.fault.flag_ufsr_unaligned_summary"),
            Self::UfsrDivByZero => crate::tr!("core.fault.flag_ufsr_divbyzero_summary"),
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::HfsrVectTbl => crate::tr!("core.fault.flag_hfsr_vecttbl_detail"),
            Self::HfsrForced => crate::tr!("core.fault.flag_hfsr_forced_detail"),
            Self::HfsrDebugEvt => crate::tr!("core.fault.flag_hfsr_debugevt_detail"),
            Self::MmfsrIaccViol => crate::tr!("core.fault.flag_mmfsr_iaccviol_detail"),
            Self::MmfsrDaccViol => crate::tr!("core.fault.flag_mmfsr_daccviol_detail"),
            Self::MmfsrMunstkErr => crate::tr!("core.fault.flag_mmfsr_munstkerr_detail"),
            Self::MmfsrMstkErr => crate::tr!("core.fault.flag_mmfsr_mstkerr_detail"),
            Self::MmfsrMlspErr => crate::tr!("core.fault.flag_mmfsr_mlsperr_detail"),
            Self::BfsrIbusErr => crate::tr!("core.fault.flag_bfsr_ibuserr_detail"),
            Self::BfsrPrecisErr => crate::tr!("core.fault.flag_bfsr_preciserr_detail"),
            Self::BfsrImprecisErr => crate::tr!("core.fault.flag_bfsr_impreciserr_detail"),
            Self::BfsrUnstkErr => crate::tr!("core.fault.flag_bfsr_unstkerr_detail"),
            Self::BfsrStkErr => crate::tr!("core.fault.flag_bfsr_stkerr_detail"),
            Self::BfsrLspErr => crate::tr!("core.fault.flag_bfsr_lsperr_detail"),
            Self::UfsrUndefInstr => crate::tr!("core.fault.flag_ufsr_undefinstr_detail"),
            Self::UfsrInvState => crate::tr!("core.fault.flag_ufsr_invstate_detail"),
            Self::UfsrInvPc => crate::tr!("core.fault.flag_ufsr_invpc_detail"),
            Self::UfsrNoCp => crate::tr!("core.fault.flag_ufsr_nocp_detail"),
            Self::UfsrStkOf => crate::tr!("core.fault.flag_ufsr_stkof_detail"),
            Self::UfsrUnaligned => crate::tr!("core.fault.flag_ufsr_unaligned_detail"),
            Self::UfsrDivByZero => crate::tr!("core.fault.flag_ufsr_divbyzero_detail"),
        }
    }
}

/// Hardware-pushed 8-word Cortex-M exception frame (`R0..R3, R12, LR, PC, xPSR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackedExceptionFrame {
    pub stack_kind: ExceptionStackKind,
    pub frame_sp: u32,
    pub r0: u32,
    pub r1: u32,
    pub r2: u32,
    pub r3: u32,
    pub r12: u32,
    pub lr: u32,
    pub pc: u32,
    pub xpsr: u32,
}

impl StackedExceptionFrame {
    pub const fn from_words(
        stack_kind: ExceptionStackKind,
        frame_sp: u32,
        words: [u32; 8],
    ) -> Self {
        Self {
            stack_kind,
            frame_sp,
            r0: words[0],
            r1: words[1],
            r2: words[2],
            r3: words[3],
            r12: words[4],
            lr: words[5],
            pc: words[6],
            xpsr: words[7],
        }
    }

    /// Thumb instruction address cleared of bit 0 for disassembler / line lookup.
    pub const fn pc_instruction_addr(&self) -> u32 {
        self.pc & !1
    }

    /// Approximate caller instruction address (`(lr & !1).saturating_sub(2)`) when `lr` is not `EXC_RETURN`.
    pub const fn lr_call_site_addr(&self) -> Option<u32> {
        if ExcReturnInfo::parse(self.lr).is_some() || self.lr < 4 {
            return None;
        }
        Some((self.lr & !1).saturating_sub(2))
    }
}

/// Raw register & memory inputs gathered at a stop point before pure fault decoding.
#[derive(Debug, Clone)]
pub struct FaultRawInputs {
    pub xpsr: Option<u32>,
    pub lr: Option<u32>,
    pub sp: Option<u32>,
    pub msp: Option<u32>,
    pub psp: Option<u32>,
    pub icsr: Option<u32>,
    pub shcsr: Option<u32>,
    pub cfsr: Option<u32>,
    pub hfsr: Option<u32>,
    pub mmfar: Option<u32>,
    pub bfar: Option<u32>,
    pub selected_stack: Option<(ExceptionStackKind, u32)>,
    pub stacked_words: Result<[u32; 8], String>,
}

/// Complete pure-domain Cortex-M fault report produced by [`decode_cortex_m_fault`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultAnalysisReport {
    pub exception: Option<CortexExceptionKind>,
    pub exc_return: Option<ExcReturnInfo>,
    pub icsr: Option<u32>,
    pub shcsr: Option<u32>,
    pub cfsr: Option<u32>,
    pub hfsr: Option<u32>,
    pub valid_mmfar: Option<u32>,
    pub valid_bfar: Option<u32>,
    pub raw_mmfar: Option<u32>,
    pub raw_bfar: Option<u32>,
    pub causes: Vec<FaultCauseId>,
    pub stacked_frame: Result<StackedExceptionFrame, String>,
    pub pc_precision: FaultPcPrecision,
    pub stack_integrity_warning: Option<String>,
}

/// Detects whether the current stop point is inside a Cortex-M Fault exception handler.
pub fn is_fault_stop<'a>(
    frame_functions: impl IntoIterator<Item = &'a str>,
    xpsr: Option<u32>,
) -> bool {
    if let Some(psr) = xpsr {
        let ipsr = (psr & 0x1FF) as u16;
        if CortexExceptionKind::from_vector_number(ipsr).is_some_and(|k| k.is_fault_vector()) {
            return true;
        }
    }
    for func in frame_functions {
        let trimmed = func.trim();
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "hardfault_handler"
                | "memmanage_handler"
                | "busfault_handler"
                | "usagefault_handler"
                | "securefault_handler"
        ) || lower.ends_with("fault_handler")
        {
            return true;
        }
    }
    false
}

/// Resolves which stack pointer (`MSP` vs `PSP`) and address holds the pushed exception frame.
///
/// Requires a confirmed `EXC_RETURN` magic link value; never falls back to a normal Thread-mode
/// stack pointer or substitutes `MSP` when `EXC_RETURN` indicates `PSP`.
pub fn select_exception_stack_pointer(
    lr: Option<u32>,
    sp: Option<u32>,
    msp: Option<u32>,
    psp: Option<u32>,
) -> Result<(ExceptionStackKind, u32, Option<ExcReturnInfo>), String> {
    let Some(exc) = lr.and_then(ExcReturnInfo::parse) else {
        return Err(crate::tr!("core.fault.err_no_exception_frame").to_owned());
    };
    let kind = exc.stack_kind();
    match kind {
        ExceptionStackKind::Psp => match psp {
            Some(addr) => Ok((kind, addr, Some(exc))),
            None => Err(crate::tr!("core.fault.err_missing_psp").to_owned()),
        },
        ExceptionStackKind::Msp => match msp.or(sp) {
            Some(addr) => Ok((kind, addr, Some(exc))),
            None => Err(crate::tr!("core.fault.err_missing_stack_pointer").to_owned()),
        },
    }
}

/// Pure decoder for Cortex-M SCB fault status registers and hardware exception stack frames.
pub fn decode_cortex_m_fault(inputs: &FaultRawInputs) -> FaultAnalysisReport {
    let vec_num = inputs
        .icsr
        .map(|v| (v & 0x1FF) as u16)
        .filter(|&v| v != 0)
        .or_else(|| inputs.xpsr.map(|v| (v & 0x1FF) as u16).filter(|&v| v != 0));
    let exception = vec_num.and_then(CortexExceptionKind::from_vector_number);
    let exc_return = inputs.lr.and_then(ExcReturnInfo::parse);

    let mut causes = Vec::new();
    if let Some(hfsr) = inputs.hfsr {
        if (hfsr & (1 << 1)) != 0 {
            causes.push(FaultCauseId::HfsrVectTbl);
        }
        if (hfsr & (1 << 30)) != 0 {
            causes.push(FaultCauseId::HfsrForced);
        }
        if (hfsr & (1 << 31)) != 0 {
            causes.push(FaultCauseId::HfsrDebugEvt);
        }
    }

    let mut valid_mmfar = None;
    let mut valid_bfar = None;
    if let Some(cfsr) = inputs.cfsr {
        // MMFSR [7:0]
        for (bit, id) in [
            (0, FaultCauseId::MmfsrIaccViol),
            (1, FaultCauseId::MmfsrDaccViol),
            (3, FaultCauseId::MmfsrMunstkErr),
            (4, FaultCauseId::MmfsrMstkErr),
            (5, FaultCauseId::MmfsrMlspErr),
        ] {
            if (cfsr & (1 << bit)) != 0 {
                causes.push(id);
            }
        }
        if (cfsr & CFSR_MMARVALID_BIT) != 0 {
            valid_mmfar = inputs.mmfar;
        }

        // BFSR [15:8]
        for (bit, id) in [
            (8, FaultCauseId::BfsrIbusErr),
            (9, FaultCauseId::BfsrPrecisErr),
            (10, FaultCauseId::BfsrImprecisErr),
            (11, FaultCauseId::BfsrUnstkErr),
            (12, FaultCauseId::BfsrStkErr),
            (13, FaultCauseId::BfsrLspErr),
        ] {
            if (cfsr & (1 << bit)) != 0 {
                causes.push(id);
            }
        }
        if (cfsr & CFSR_BFARVALID_BIT) != 0 {
            valid_bfar = inputs.bfar;
        }

        // UFSR [31:16]
        for (bit, id) in [
            (16, FaultCauseId::UfsrUndefInstr),
            (17, FaultCauseId::UfsrInvState),
            (18, FaultCauseId::UfsrInvPc),
            (19, FaultCauseId::UfsrNoCp),
            (20, FaultCauseId::UfsrStkOf),
            (24, FaultCauseId::UfsrUnaligned),
            (25, FaultCauseId::UfsrDivByZero),
        ] {
            if (cfsr & (1 << bit)) != 0 {
                causes.push(id);
            }
        }
    }

    let has_mode_observation = inputs.icsr.is_some() || inputs.xpsr.is_some();
    let confirmed_exception_context =
        exc_return.is_some() && (!has_mode_observation || exception.is_some());

    let has_stacking_err = causes.iter().any(|c| c.is_stacking_failure());
    let mut stack_integrity_warning = if has_stacking_err {
        Some(crate::tr!("core.fault.warn_stacking_error").to_owned())
    } else {
        None
    };

    if confirmed_exception_context
        && let Some((_, sp)) = inputs.selected_stack
        && (sp & 0x3) != 0
        && stack_integrity_warning.is_none()
    {
        stack_integrity_warning = Some(crate::tr!("core.fault.warn_unaligned_sp", sp = sp));
    }

    let stacked_frame = if !confirmed_exception_context {
        Err(inputs
            .stacked_words
            .as_ref()
            .err()
            .cloned()
            .unwrap_or_else(|| crate::tr!("core.fault.err_no_exception_frame").to_owned()))
    } else {
        match (&inputs.selected_stack, &inputs.stacked_words, exc_return) {
            (Some((kind, _)), _, Some(exc)) if *kind != exc.stack_kind() => {
                Err(match exc.stack_kind() {
                    ExceptionStackKind::Psp => crate::tr!("core.fault.err_missing_psp").to_owned(),
                    ExceptionStackKind::Msp => {
                        crate::tr!("core.fault.err_missing_stack_pointer").to_owned()
                    }
                })
            }
            (Some((kind, sp)), Ok(words), Some(_)) => {
                Ok(StackedExceptionFrame::from_words(*kind, *sp, *words))
            }
            (_, Err(err), _) => Err(err.clone()),
            (None, _, _) | (_, _, None) => {
                Err(crate::tr!("core.fault.err_no_exception_frame").to_owned())
            }
        }
    };

    let has_synchronous_exact = causes.iter().any(|c| {
        matches!(
            c,
            FaultCauseId::BfsrPrecisErr
                | FaultCauseId::BfsrIbusErr
                | FaultCauseId::MmfsrIaccViol
                | FaultCauseId::MmfsrDaccViol
                | FaultCauseId::UfsrUndefInstr
                | FaultCauseId::UfsrInvState
                | FaultCauseId::UfsrNoCp
                | FaultCauseId::UfsrUnaligned
                | FaultCauseId::UfsrDivByZero
        )
    });

    let pc_precision = if has_stacking_err
        || stacked_frame.is_err()
        || stack_integrity_warning.is_some()
        || causes.contains(&FaultCauseId::HfsrVectTbl)
        || exception.is_none()
        || causes.is_empty()
    {
        FaultPcPrecision::UnknownOrStackingFailure
    } else if causes.contains(&FaultCauseId::BfsrImprecisErr) && !has_synchronous_exact {
        FaultPcPrecision::ApproximateAsynchronous
    } else {
        FaultPcPrecision::ExactFaultingInstruction
    };

    FaultAnalysisReport {
        exception,
        exc_return,
        icsr: inputs.icsr,
        shcsr: inputs.shcsr,
        cfsr: inputs.cfsr,
        hfsr: inputs.hfsr,
        valid_mmfar,
        valid_bfar,
        raw_mmfar: inputs.mmfar,
        raw_bfar: inputs.bfar,
        causes,
        stacked_frame,
        pc_precision,
        stack_integrity_warning,
    }
}

/// Global symbol entry extracted from an ELF32/ELF64 `.symtab` section (used for `_SEGGER_RTT`
/// control-block auto-discovery and non-halting Live Watch symbol address lookup).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfSymbolInfo {
    pub name: String,
    pub address: u64,
    pub size: u64,
    pub is_object: bool,
}

/// Looks up a named symbol in an ELF32/ELF64 `.symtab` without spawning external tools.
/// Returns `None` on malformed/stripped inputs instead of panicking.
pub fn find_elf_symbol(bytes: &[u8], target_name: &str) -> Option<ElfSymbolInfo> {
    let target = target_name.trim();
    if target.is_empty() {
        return None;
    }
    scan_elf_symtab(bytes, |sym| sym.name == target)
        .into_iter()
        .next()
}

/// Checks whether `[address .. address + byte_size)` falls inside any static `STT_OBJECT` symbol
/// in an ELF32/ELF64 `.symtab`.
///
/// Returns `None` if the ELF contains no `STT_OBJECT` symbols (e.g. stripped `.symtab`),
/// `Some(true)` if covered by a static object symbol, and `Some(false)` if outside all static objects.
pub fn elf_has_static_object_covering(
    bytes: &[u8],
    address: u64,
    byte_size: usize,
) -> Option<bool> {
    if byte_size == 0 || address == 0 {
        return Some(false);
    }
    let objects = scan_elf_symtab(bytes, |sym| {
        sym.is_object && sym.size > 0 && sym.address != 0
    });
    if objects.is_empty() {
        return None;
    }
    let end = address.checked_add(byte_size as u64)?;
    Some(objects.iter().any(|sym| {
        let sym_end = sym.address.saturating_add(sym.size);
        address >= sym.address && end <= sym_end
    }))
}

fn scan_elf_symtab(
    bytes: &[u8],
    mut predicate: impl FnMut(&ElfSymbolInfo) -> bool,
) -> Vec<ElfSymbolInfo> {
    let mut found = Vec::new();
    let Some(()) = (|| -> Option<()> {
        if bytes.len() < 0x34 || &bytes[..4] != b"\x7fELF" {
            return None;
        }
        let is64 = match bytes[4] {
            1 => false,
            2 => true,
            _ => return None,
        };
        let le = match bytes[5] {
            1 => true,
            2 => false,
            _ => return None,
        };
        let rd = |off: usize, len: usize| -> Option<u64> {
            let s = bytes.get(off..off.checked_add(len)?)?;
            let mut v = 0u64;
            for i in 0..len {
                let b = if le { s[len - 1 - i] } else { s[i] };
                v = (v << 8) | u64::from(b);
            }
            Some(v)
        };
        let (shoff, shentsize, shnum) = if is64 {
            (rd(0x28, 8)?, rd(0x3A, 2)?, rd(0x3C, 2)?)
        } else {
            (rd(0x20, 4)?, rd(0x2E, 2)?, rd(0x30, 2)?)
        };
        if shoff == 0 || shnum == 0 {
            return None;
        }
        let min_sh = if is64 { 0x40 } else { 0x28 };
        if shentsize < min_sh {
            return None;
        }
        let section = |idx: u64| -> Option<(u32, u32, &[u8], u64)> {
            let base = usize::try_from(shoff.checked_add(idx.checked_mul(shentsize)?)?).ok()?;
            let sh_type = rd(base + 4, 4)? as u32;
            let (off, size, link, entsize) = if is64 {
                (
                    usize::try_from(rd(base + 0x18, 8)?).ok()?,
                    usize::try_from(rd(base + 0x20, 8)?).ok()?,
                    rd(base + 0x28, 4)? as u32,
                    rd(base + 0x38, 8)?,
                )
            } else {
                (
                    usize::try_from(rd(base + 0x10, 4)?).ok()?,
                    usize::try_from(rd(base + 0x14, 4)?).ok()?,
                    rd(base + 0x18, 4)? as u32,
                    rd(base + 0x24, 4)?,
                )
            };
            let data = if sh_type == 8 {
                &[][..]
            } else {
                bytes.get(off..off.checked_add(size)?)?
            };
            Some((sh_type, link, data, entsize))
        };

        for idx in 0..shnum {
            let Some((sh_type, link, sym_data, entsize)) = section(idx) else {
                continue;
            };
            // SHT_SYMTAB == 2
            if sh_type != 2 || u64::from(link) >= shnum {
                continue;
            }
            let min_sym = if is64 { 24usize } else { 16usize };
            let stride = usize::try_from(entsize)
                .ok()
                .unwrap_or(min_sym)
                .max(min_sym);
            let Some((_, _, strtab, _)) = section(u64::from(link)) else {
                continue;
            };
            let count = sym_data.len() / stride;
            for s_ix in 0..count {
                let base = s_ix * stride;
                let entry = &sym_data[base..base + min_sym];
                let rd_e = |o: usize, l: usize| -> u64 {
                    let mut v = 0u64;
                    for i in 0..l {
                        let b = if le {
                            entry[o + l - 1 - i]
                        } else {
                            entry[o + i]
                        };
                        v = (v << 8) | u64::from(b);
                    }
                    v
                };
                let (st_name, st_value, st_size, st_info, st_shndx) = if is64 {
                    (
                        rd_e(0, 4) as usize,
                        rd_e(8, 8),
                        rd_e(16, 8),
                        entry[4],
                        rd_e(6, 2) as u16,
                    )
                } else {
                    (
                        rd_e(0, 4) as usize,
                        rd_e(4, 4),
                        rd_e(8, 4),
                        entry[12],
                        rd_e(14, 2) as u16,
                    )
                };
                // Skip SHN_UNDEF (0)
                if st_shndx == 0 || st_name == 0 || st_name >= strtab.len() {
                    continue;
                }
                let raw_name = strtab[st_name..].split(|&b| b == 0).next().unwrap_or(&[]);
                if raw_name.is_empty() {
                    continue;
                }
                let Ok(name_str) = std::str::from_utf8(raw_name) else {
                    continue;
                };
                let st_type = st_info & 0x0F;
                let info = ElfSymbolInfo {
                    name: name_str.to_owned(),
                    address: st_value,
                    size: st_size,
                    // STT_OBJECT == 1
                    is_object: st_type == 1,
                };
                if predicate(&info) {
                    found.push(info);
                }
            }
        }
        Some(())
    })() else {
        return Vec::new();
    };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_div_by_zero_and_precise_bus_fault_with_psp_and_msp() {
        // Case 1: Escalated HardFault from UsageFault DIVBYZERO on Thread PSP (0xFFFFFFFD)
        let inputs = FaultRawInputs {
            xpsr: Some(0x0100_0003), // IPSR = 3 (HardFault)
            lr: Some(0xFFFF_FFFD),   // Thread mode, PSP, standard 8-word frame
            sp: Some(0x2000_4F80),
            msp: Some(0x2000_4F80),
            psp: Some(0x2000_1200),
            icsr: Some(3),
            shcsr: Some(0),
            cfsr: Some(1 << 25), // UFSR.DIVBYZERO
            hfsr: Some(1 << 30), // HFSR.FORCED
            mmfar: Some(0xDEAD_BEEF),
            bfar: Some(0xDEAD_BEEF),
            selected_stack: Some((ExceptionStackKind::Psp, 0x2000_1200)),
            stacked_words: Ok([
                100,
                0,
                2,
                3,
                12,
                0x0800_0211, // stacked LR
                0x0800_0184, // stacked PC (UDIV instruction)
                0x6100_0000,
            ]),
        };

        let (kind, chosen_sp, exc) =
            select_exception_stack_pointer(inputs.lr, inputs.sp, inputs.msp, inputs.psp).unwrap();
        assert_eq!(kind, ExceptionStackKind::Psp);
        assert_eq!(chosen_sp, 0x2000_1200);
        assert!(exc.unwrap().uses_psp);

        let report = decode_cortex_m_fault(&inputs);
        assert_eq!(report.exception, Some(CortexExceptionKind::HardFault));
        assert!(report.causes.contains(&FaultCauseId::HfsrForced));
        assert!(report.causes.contains(&FaultCauseId::UfsrDivByZero));
        // BFARVALID & MMARVALID are NOT set, so valid_bfar / valid_mmfar must be None!
        assert_eq!(report.valid_bfar, None);
        assert_eq!(report.valid_mmfar, None);
        assert_eq!(
            report.pc_precision,
            FaultPcPrecision::ExactFaultingInstruction
        );
        let frame = report.stacked_frame.unwrap();
        assert_eq!(frame.pc_instruction_addr(), 0x0800_0184);
        assert_eq!(frame.lr_call_site_addr(), Some(0x0800_020E));

        // Case 2: Precise BusFault accessing invalid peripheral address 0x5FFF_0000 on MSP (0xFFFFFFF9)
        let bus_inputs = FaultRawInputs {
            xpsr: Some(0x0100_0003),
            lr: Some(0xFFFF_FFF9),
            sp: Some(0x2000_4FC0),
            msp: Some(0x2000_4FC0),
            psp: Some(0),
            icsr: Some(3),
            shcsr: Some(0),
            cfsr: Some((1 << 9) | CFSR_BFARVALID_BIT), // PRECISERR | BFARVALID
            hfsr: Some(1 << 30),
            mmfar: Some(0),
            bfar: Some(0x5FFF_0000),
            selected_stack: Some((ExceptionStackKind::Msp, 0x2000_4FC0)),
            stacked_words: Ok([
                0x5FFF_0000,
                0,
                0,
                0,
                0,
                0x0800_0115,
                0x0800_0142,
                0x2100_0000,
            ]),
        };
        let bus_report = decode_cortex_m_fault(&bus_inputs);
        assert_eq!(bus_report.valid_bfar, Some(0x5FFF_0000));
        assert!(bus_report.causes.contains(&FaultCauseId::BfsrPrecisErr));
        assert_eq!(
            bus_report.pc_precision,
            FaultPcPrecision::ExactFaultingInstruction
        );

        // Case 3: Imprecise BusFault & Stacking error classification
        let imp_inputs = FaultRawInputs {
            cfsr: Some(1 << 10), // IMPRECISERR only
            ..bus_inputs.clone()
        };
        assert_eq!(
            decode_cortex_m_fault(&imp_inputs).pc_precision,
            FaultPcPrecision::ApproximateAsynchronous
        );

        let stk_inputs = FaultRawInputs {
            cfsr: Some(1 << 12), // STKERR
            ..bus_inputs
        };
        let stk_report = decode_cortex_m_fault(&stk_inputs);
        assert_eq!(
            stk_report.pc_precision,
            FaultPcPrecision::UnknownOrStackingFailure
        );
        assert!(stk_report.stack_integrity_warning.is_some());
    }

    #[test]
    fn finds_segger_rtt_and_global_variables_in_elf32_symtab() {
        // Synthesize a valid little-endian ELF32 with `.symtab` and `.strtab`.
        let strtab = b"\0_SEGGER_RTT\0g_tick_count\0";
        let mut symtab = vec![0u8; 16]; // null symbol 0
        let push_sym = |buf: &mut Vec<u8>, name_off: u32, addr: u32, size: u32, info: u8| {
            buf.extend_from_slice(&name_off.to_le_bytes());
            buf.extend_from_slice(&addr.to_le_bytes());
            buf.extend_from_slice(&size.to_le_bytes());
            buf.push(info);
            buf.push(0);
            buf.extend_from_slice(&1u16.to_le_bytes()); // st_shndx = 1
        };
        push_sym(&mut symtab, 1, 0x2000_0400, 168, 0x11); // STB_GLOBAL | STT_OBJECT
        push_sym(&mut symtab, 13, 0x2000_0004, 4, 0x11);

        let mut elf = vec![0u8; 0x34];
        let sym_off = elf.len() as u32;
        elf.extend_from_slice(&symtab);
        let str_off = elf.len() as u32;
        elf.extend_from_slice(strtab);
        let shoff = elf.len() as u32;

        let mut push_sh = |ty: u32, off: u32, size: u32, link: u32, entsize: u32| {
            let mut sh = [0u8; 0x28];
            sh[4..8].copy_from_slice(&ty.to_le_bytes());
            sh[0x10..0x14].copy_from_slice(&off.to_le_bytes());
            sh[0x14..0x18].copy_from_slice(&size.to_le_bytes());
            sh[0x18..0x1C].copy_from_slice(&link.to_le_bytes());
            sh[0x24..0x28].copy_from_slice(&entsize.to_le_bytes());
            elf.extend_from_slice(&sh);
        };
        push_sh(0, 0, 0, 0, 0); // #0 null
        push_sh(8, 0, 0x5000, 0, 0); // #1 .bss
        push_sh(2, sym_off, symtab.len() as u32, 3, 16); // #2 .symtab -> link #3
        push_sh(3, str_off, strtab.len() as u32, 0, 0); // #3 .strtab

        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 1;
        elf[5] = 1;
        elf[6] = 1;
        elf[0x20..0x24].copy_from_slice(&shoff.to_le_bytes());
        elf[0x2E..0x30].copy_from_slice(&0x28u16.to_le_bytes());
        elf[0x30..0x32].copy_from_slice(&4u16.to_le_bytes());

        let rtt = find_elf_symbol(&elf, "_SEGGER_RTT").expect("find _SEGGER_RTT");
        assert_eq!(rtt.address, 0x2000_0400);
        assert_eq!(rtt.size, 168);
        assert!(rtt.is_object);

        let tick = find_elf_symbol(&elf, "g_tick_count").expect("find g_tick_count");
        assert_eq!(tick.address, 0x2000_0004);
        assert_eq!(tick.size, 4);
        assert!(find_elf_symbol(&elf, "absent").is_none());
    }
}
