//! Explicit candidate inference provider. Preserve the historical CPU path.
use anyhow::{bail, Result};
use clap::ValueEnum;
use ort::session::Session;
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Cpu,
    Xnnpack,
}

pub const XNNPACK_RECIPE: &str = "xnnpack-single-thread-v1";
pub const XNNPACK_IDENTITY: &str = "inference_runtime_xnnpack_v1_executable_sha256";

impl Provider {
    pub fn validate(self, threads: usize) -> Result<()> {
        if threads == 0 { bail!("--threads must be positive"); }
        if self == Self::Xnnpack {
            if threads != 1 { bail!("XNNPACK candidate requires --threads 1"); }
            if !cfg!(all(feature = "xnnpack", target_os = "linux", target_arch = "aarch64")) {
                bail!("XNNPACK candidate requires an explicitly enabled Linux ARM64 build");
            }
        }
        Ok(())
    }

    pub fn session(self, env: &ort::environment::Environment, path: &Path,
                   threads: usize) -> Result<Session> {
        self.validate(threads)?;
        let mut builder = Session::builder(env)?.with_intra_threads(threads)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        match self {
            Self::Cpu => Ok(builder.commit_from_file(path)?),
            Self::Xnnpack => {
                #[cfg(all(feature = "xnnpack", target_os = "linux", target_arch = "aarch64"))]
                {
                    if !ort::info().contains("402979a") {
                        bail!("Unexpected ORT source for the XNNPACK candidate");
                    }
                    // Registration failure is fatal, not an implicit CPU retry.
                    // Ordinary unsupported operators may still execute on CPU.
                    let mut builder = builder.with_intra_op_spinning(false)
                        .map_err(|e| anyhow::anyhow!("{e}"))?
                        .with_execution_providers([ort::ep::XNNPACK::default()
                            .with_intra_op_num_threads(std::num::NonZeroUsize::new(1).unwrap())
                            .build().error_on_failure()])
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok(builder.commit_from_file(path)?)
                }
                #[cfg(not(all(feature = "xnnpack", target_os = "linux", target_arch = "aarch64")))]
                { bail!("XNNPACK not compiled for this target"); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_settings_are_explicit_and_bounded() {
        assert_eq!(Provider::default(), Provider::Cpu);
        assert!(Provider::Cpu.validate(1).is_ok());
        assert!(Provider::Cpu.validate(3).is_ok());
        assert!(Provider::Cpu.validate(0).is_err());
        assert!(Provider::Xnnpack.validate(2).is_err());
        assert_eq!(Provider::Xnnpack.validate(1).is_ok(),
            cfg!(all(feature = "xnnpack", target_os = "linux", target_arch = "aarch64")));
    }
}
