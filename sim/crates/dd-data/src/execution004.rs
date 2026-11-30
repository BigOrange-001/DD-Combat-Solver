//! Fail-closed execution boundary. No IO, codecs or lazy table construction.
use std::cell::Cell;
thread_local! { static DEPTH: Cell<u32> = const { Cell::new(0) }; static VIOLATIONS: Cell<u64> = const { Cell::new(0) }; }
pub struct Kernel;
pub fn enter() -> Kernel {
    DEPTH.with(|d| d.set(d.get() + 1));
    Kernel
}
impl Drop for Kernel {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get() - 1));
    }
}
pub fn violations() -> u64 {
    VIOLATIONS.with(Cell::get)
}
pub fn outside(operation: &str) -> Result<(), String> {
    if DEPTH.with(Cell::get) > 0 {
        VIOLATIONS.with(|v| v.set(v.get() + 1));
        return Err(format!(
            "无法预测: {operation} is forbidden inside decision execution"
        ));
    }
    Ok(())
}
