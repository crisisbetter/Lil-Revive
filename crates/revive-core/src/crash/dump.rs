//! Minidump analysis without symbols: exception, faulting module and offset, and
//! which modules have addresses on the crashing thread's stack.
use crate::{model::*, util::*};
use anyhow::Result;
use minidump::*;
use std::path::Path;

pub fn analyze(p: &Path) -> Result<CrashRecord> {
    let d = Minidump::read_path(p).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let ex = d.get_stream::<MinidumpException>().map_err(|_| anyhow::anyhow!("it contains no exception"))?;
    let modules = d.get_stream::<MinidumpModuleList>().unwrap_or_default();
    let code = ex.raw.exception_record.exception_code;
    let addr = ex.raw.exception_record.exception_address;
    let hit = modules.module_at_address(addr);
    let mut stack_modules: Vec<String> = vec![];
    let ptr = d
        .get_stream::<MinidumpSystemInfo>()
        .map(|s| if matches!(s.cpu, system_info::Cpu::X86) { 4 } else { 8 })
        .unwrap_or(8usize);
    let mem = d.get_memory().unwrap_or_default();
    if let Ok(threads) = d.get_stream::<MinidumpThreadList>() {
        if let Some(stack) = threads.get_thread(ex.thread_id).and_then(|t| t.stack_memory(&mem)) {
            for w in stack.bytes().chunks_exact(ptr).take(16384) {
                let a = if ptr == 4 { u32::from_le_bytes(w.try_into()?) as u64 } else { u64::from_le_bytes(w.try_into()?) };
                if let Some(m) = modules.module_at_address(a) {
                    let n = base(&m.code_file());
                    if !stack_modules.contains(&n) {
                        stack_modules.push(n);
                    }
                }
            }
        }
    }
    let detail = (code == 0xC0000005 && ex.raw.exception_record.number_parameters >= 2).then(|| {
        let i = &ex.raw.exception_record.exception_information;
        let what = match i[0] { 0 => "reading", 1 => "writing", _ => "executing" };
        format!("The program failed {what} address 0x{:x}{}", i[1], if i[1] < 0x10000 { " (a null pointer)" } else { "" })
    });
    Ok(CrashRecord {
        time: mtime(p),
        source: "Crash dump".into(),
        signature: CrashSignature {
            exception: Some(super::exception_label(code)),
            module: hit.map(|m| base(&m.code_file())),
            offset: hit.map(|m| addr - m.base_address()),
        },
        file: Some(p.into()),
        stack_modules,
        detail,
    })
}

/// Final component of a Windows path, on any host.
fn base(p: &str) -> String {
    p.rsplit(['\\', '/']).next().unwrap_or(p).to_string()
}
