mod capacity;
pub mod borrowed;
mod capture;
mod comparison;
pub mod configured;
pub mod direct;
mod inputs;
pub mod knowledge;
pub mod measurements;
pub mod needs;
pub mod probe;
pub mod publication;
pub mod read;
mod scratch;
pub mod sidecar;

pub use capture::{
    BeginCapture, BrowserCapturePlan, Capture, CapturePlan, CaptureReport, NativeCapturePlan,
    begin, begin_browser, begin_native, begin_python_script, begin_with_cache,
};
pub use comparison::{CaptureMetric, DeclaredInputs, RunComparison, compare_runs};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("core: {0}")]
    Core(#[from] hunin_core::project::Error),
    #[error("execution: {0}")]
    Execution(#[from] hunin_core::execution::ExecutionError),
    #[error("runtime: {0}")]
    Runtime(#[from] hunin_runtimes::Error),
    #[error("platform: {0}")]
    Platform(#[from] hunin_platforms::process::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("capture: {0}")]
    Invalid(&'static str),
}
