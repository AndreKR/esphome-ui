use std::{ffi::OsString, path::Path};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::{
    process::Command,
    time::{timeout, Duration},
};

pub const MANAGED_INSTALL_DIR: &str = ".esphome-installation";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum InvocationSettings {
    LocalBinary {
        executable: String,
    },
    ManagedInstallation,
    PythonModule {
        python: String,
    },
    Docker {
        image: String,
        extra_args: Vec<String>,
    },
    Custom {
        command_template: String,
    },
}

/// Builds a command for an ESPHome operation.
pub fn build_command(
    invocation: &InvocationSettings,
    project_dir: &Path,
    mut esphome_args: Vec<String>,
    config_arg: Option<&str>,
) -> Result<(OsString, Vec<String>)> {
    if let Some(config_arg) = config_arg {
        esphome_args.push(config_arg.into());
    }
    match invocation {
        InvocationSettings::LocalBinary { executable } => {
            Ok((OsString::from(executable), esphome_args))
        }
        InvocationSettings::ManagedInstallation => {
            Ok((managed_install_esphome_path(project_dir), esphome_args))
        }
        InvocationSettings::PythonModule { python } => {
            let mut args = vec!["-m".into(), "esphome".into()];
            args.extend(esphome_args);
            Ok((OsString::from(python), args))
        }
        InvocationSettings::Docker { image, extra_args } => {
            let mut args = vec![
                "run".into(),
                "--rm".into(),
                "-v".into(),
                format!("{}:/config", project_dir.display()),
                "-w".into(),
                "/config".into(),
            ];
            args.extend(extra_args.clone());
            args.push(image.clone());
            args.extend(esphome_args);
            Ok((OsString::from("docker"), args))
        }
        InvocationSettings::Custom { command_template } => {
            let command = command_template
                .replace("{project_dir}", &project_dir.to_string_lossy())
                .replace("{config}", config_arg.unwrap_or_default())
                .replace("{args}", &esphome_args.join(" "));
            let parts =
                shell_words::split(&command).context("failed to parse custom command template")?;
            let (program, args) = parts
                .split_first()
                .ok_or_else(|| anyhow!("custom command template is empty"))?;
            Ok((OsString::from(program), args.to_vec()))
        }
    }
}

/// Reads the configured ESPHome version.
pub async fn read_version(invocation: &InvocationSettings, project_dir: &Path) -> Option<String> {
    let (program, args) =
        build_command(invocation, project_dir, vec!["version".into()], None).ok()?;
    let output = timeout(
        Duration::from_secs(5),
        Command::new(program)
            .args(args)
            .current_dir(project_dir)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = if output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).to_string()
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

/// Reads the fully resolved ESPHome configuration.
pub async fn read_resolved_config(
    invocation: &InvocationSettings,
    project_dir: &Path,
    config_arg: &str,
) -> Result<serde_yaml::Value, String> {
    let command = build_command(
        invocation,
        project_dir,
        vec!["config".into(), "--show-secrets".into()],
        Some(config_arg),
    )
    .map_err(|error| format!("failed to build ESPHome config command: {error}"))?;
    read_resolved_config_output(command, project_dir).await
}

/// Returns the managed ESPHome executable path.
pub fn managed_install_esphome_path(project_dir: &Path) -> OsString {
    let install_dir = project_dir.join(MANAGED_INSTALL_DIR);
    if cfg!(windows) {
        install_dir
            .join("Scripts")
            .join("esphome.exe")
            .into_os_string()
    } else {
        install_dir.join("bin").join("esphome").into_os_string()
    }
}

/// Returns the managed Python executable path.
pub fn managed_install_python_path(install_dir: &Path) -> OsString {
    if cfg!(windows) {
        install_dir
            .join("Scripts")
            .join("python.exe")
            .into_os_string()
    } else {
        install_dir.join("bin").join("python").into_os_string()
    }
}

/// Reads the managed ESPHome installation version.
pub async fn read_managed_install_version(executable_path: &Path) -> Option<String> {
    let output = timeout(
        Duration::from_secs(3),
        Command::new(executable_path).arg("version").output(),
    )
    .await
    .ok()?
    .ok()?;
    let text = if output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).to_string()
    } else {
        String::from_utf8_lossy(&output.stdout).to_string()
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

/// Runs an ESPHome config command and parses its YAML output.
async fn read_resolved_config_output(
    command: (OsString, Vec<String>),
    project_dir: &Path,
) -> Result<serde_yaml::Value, String> {
    let (program, args) = command;
    let output = timeout(
        Duration::from_secs(20),
        Command::new(program)
            .args(args)
            .current_dir(project_dir)
            .output(),
    )
    .await
    .map_err(|_| "ESPHome config command timed out after 20 seconds".to_string())?
    .map_err(|error| format!("failed to start ESPHome config command: {error}"))?;
    if !output.status.success() {
        let stderr = stderr_summary(&output.stderr);
        tracing::debug!(
            status = ?output.status.code(),
            "ESPHome config command failed while reading device metadata"
        );
        return Err(match stderr {
            Some(stderr) => format!(
                "ESPHome config command failed with exit code {}: {stderr}",
                output
                    .status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            ),
            None => format!(
                "ESPHome config command failed with exit code {}",
                output
                    .status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            ),
        });
    }
    if let Some(config) = parse_config_output(&output.stdout) {
        return Ok(config);
    }
    tracing::debug!("ESPHome config output could not be parsed while reading device metadata");
    Err("ESPHome config output could not be parsed as YAML".to_string())
}

/// Returns the first non-empty stderr line, truncated for diagnostics.
fn stderr_summary(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let summary = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .chars()
        .take(240)
        .collect::<String>();
    Some(summary)
}

/// Parses YAML from ESPHome config command output.
fn parse_config_output(output: &[u8]) -> Option<serde_yaml::Value> {
    // First try the output as pure YAML.
    if let Ok(config) = serde_yaml::from_slice(output) {
        return Some(config);
    }

    // ESPHome can prefix the YAML with output; retry from known root keys.
    let text = String::from_utf8_lossy(output);
    for marker in ["esphome:", "substitutions:"] {
        if let Some(index) = text.find(marker) {
            if let Ok(config) = serde_yaml::from_str(&text[index..]) {
                return Some(config);
            }
        }
    }

    // As a final fallback, discard one unrecognised leading line.
    if let Some(index) = text.find('\n') {
        if let Ok(config) = serde_yaml::from_str(&text[index + 1..]) {
            return Some(config);
        }
    }

    // None of the output variants contained a parseable configuration.
    None
}
