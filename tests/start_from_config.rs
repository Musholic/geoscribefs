mod common;

use crate::common::{
    TestResult, get_random_addr, process::ServerHandle, temp_volume, wait_for_server,
};
use geoscribefs::client::GeoScribeClient;
use geoscribefs::config::DEFAULT_CONFIG_PATH;
use geoscribefs::volume_manager::FsBackend;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use tempfile::NamedTempFile;
use test_log::test;
use tokio::process::Command;

/// Removes the default config file when the test ends, so repeated runs start clean.
struct DefaultConfigGuard;

impl Drop for DefaultConfigGuard {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(DEFAULT_CONFIG_PATH) {
            tracing::warn!(error = %e, "Failed to remove default config file");
        }
    }
}

/// Spawns the server binary with `args`, optionally providing the
/// `GEOSCRIBE_TOKEN` environment variable, and returns a handle that stops
/// the server when the test ends.
fn spawn_server(
    args: &[&str],
    env_token: Option<&str>,
) -> Result<ServerHandle, Box<dyn std::error::Error + Send + Sync>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_geoscribefs"));
    command
        .args(args)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(token) = env_token {
        command.env(geoscribefs::cli::TOKEN_ENV_VAR, token);
    }
    Ok(ServerHandle::new(command.spawn()?, None))
}

/// Also serves clients from the address the config file declares.
#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_server_starts_from_default_config_path() -> TestResult {
    let _config_guard = DefaultConfigGuard;
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let token = format!("{:x}", rand::random::<u64>());

    std::fs::create_dir_all("/etc/geoscribefs")?;
    std::fs::write(
        DEFAULT_CONFIG_PATH,
        format!(
            "addr = \"{addr}\"\n\
             \n\
             [[volumes]]\n\
             path = \"{}\"\n",
            temp_vol.volume.path().display()
        ),
    )?;

    let mut server = spawn_server(&["start"], Some(&token))?;

    wait_for_server(&addr).await;

    let mut client = GeoScribeClient::connect(addr.clone(), token).await?;
    let status = client.status().await?;
    assert!(
        status.contains(&format!("Addr: {addr}")),
        "server should report the address from the config file, got: {status}"
    );

    server.shutdown().await;
    Ok(())
}

/// Writes a config file for `addr` serving `volume_path` as a `[[volumes]]`
/// entry, optionally carrying a token, and restricts its permissions to the
/// given mode.
fn write_config(
    addr: &str,
    volume_path: &std::path::Path,
    token: Option<&str>,
    mode: u32,
) -> Result<NamedTempFile, Box<dyn std::error::Error + Send + Sync>> {
    let mut config_file = NamedTempFile::new()?;
    let mut config = format!("addr = \"{addr}\"\n");
    if let Some(token) = token {
        config.push_str(&format!("token = \"{token}\"\n"));
    }
    config.push_str(&format!(
        "\n[[volumes]]\npath = \"{}\"\n",
        volume_path.display()
    ));
    config_file.write_all(config.as_bytes())?;
    std::fs::set_permissions(config_file.path(), std::fs::Permissions::from_mode(mode))?;
    Ok(config_file)
}

/// `--token` must never reach the process list, so the parser rejects it
/// even in the position where it used to be valid.
#[test(tokio::test)]
async fn test_start_refuses_token_flag_before_subcommand() -> TestResult {
    let (success, stderr) = run_server_to_completion(&["--token", "some-token", "start"]).await?;

    assert!(
        !success,
        "the CLI should refuse a command-line token; stderr: {stderr}"
    );
    assert!(
        stderr.contains("unexpected argument"),
        "the parser should reject the removed flag, got: {stderr}"
    );
    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_env_token_takes_precedence_over_config_token() -> TestResult {
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let env_token = "env-token";

    // The config carries a different token; the env var must win.
    let config_file = write_config(
        &addr,
        temp_vol.volume.path(),
        Some("config-file-token"),
        0o600,
    )?;

    let mut server = spawn_server(
        &["start", "--config", &config_file.path().to_string_lossy()],
        Some(env_token),
    )?;

    wait_for_server(&addr).await;

    // Authenticating with the env token proves it is the token the server
    // uses; had the config token won, this client would be rejected.
    let mut client = GeoScribeClient::connect(addr.clone(), env_token.to_string()).await?;
    let status = client.status().await?;
    assert!(
        status.contains(&format!("Addr: {addr}")),
        "server should report the address from the config file, got: {status}"
    );

    server.shutdown().await;
    Ok(())
}

#[test(tokio::test)]
async fn test_start_fails_naming_unknown_config_key() -> TestResult {
    let addr = get_random_addr();
    let mut config_file = NamedTempFile::new()?;
    config_file.write_all(format!("addr = \"{addr}\"\ntokne = \"s3cret\"\n").as_bytes())?;
    std::fs::set_permissions(config_file.path(), std::fs::Permissions::from_mode(0o600))?;

    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;

    assert!(
        !success,
        "server should refuse an unknown config key; stderr: {stderr}"
    );
    assert!(
        stderr.contains("tokne"),
        "error should name the misspelled key, got: {stderr}"
    );
    Ok(())
}

#[test(tokio::test)]
async fn test_start_refuses_addr_flag() -> TestResult {
    let addr = get_random_addr();

    let (success, stderr) = run_server_to_completion(&["--addr", &addr, "start"]).await?;

    assert!(
        !success,
        "server should refuse --addr on start; stderr: {stderr}"
    );
    assert!(
        stderr.contains("listen address"),
        "error should explain where the listen address comes from, got: {stderr}"
    );
    Ok(())
}

#[test(tokio::test)]
async fn test_start_fails_on_wrong_typed_config_value() -> TestResult {
    let addr = get_random_addr();
    let mut config_file = NamedTempFile::new()?;
    config_file
        .write_all(format!("addr = \"{addr}\"\nreplication_interval = \"soon\"\n").as_bytes())?;
    std::fs::set_permissions(config_file.path(), std::fs::Permissions::from_mode(0o600))?;

    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;

    assert!(
        !success,
        "server should refuse a wrong-typed config value; stderr: {stderr}"
    );
    assert!(
        stderr.contains("invalid type"),
        "error should name the problem, got: {stderr}"
    );
    Ok(())
}

#[test(tokio::test)]
async fn test_start_fails_actionably_without_any_token() -> TestResult {
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let config_file = write_config(&addr, temp_vol.volume.path(), None, 0o600)?;

    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;

    assert!(
        !success,
        "server should fail to start without a token; stderr: {stderr}"
    );
    assert!(
        stderr.contains("GEOSCRIBE_TOKEN"),
        "error should tell the operator how to provide a token, got: {stderr}"
    );
    Ok(())
}

/// Runs the server binary to completion and returns whether it exited
/// successfully plus its stderr. Fails the test if the server does not exit
/// on its own (i.e. it started serving instead of refusing).
async fn run_server_to_completion(
    args: &[&str],
) -> Result<(bool, String), Box<dyn std::error::Error + Send + Sync>> {
    let stderr_file = NamedTempFile::new()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_geoscribefs"))
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file.reopen()?))
        .spawn()?;
    let status = match tokio::time::timeout(std::time::Duration::from_secs(10), child.wait()).await
    {
        Ok(status) => status?,
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            panic!("the server kept running; expected it to refuse to start");
        }
    };
    let stderr = std::fs::read_to_string(stderr_file.path())?;
    Ok((status.success(), stderr))
}

#[test(tokio::test)]
async fn test_start_refuses_config_token_in_group_readable_file() -> TestResult {
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let config_file = write_config(
        &addr,
        temp_vol.volume.path(),
        Some("config-file-token"),
        0o644,
    )?;

    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;

    assert!(!success, "server should refuse to start; stderr: {stderr}");
    assert!(
        stderr.contains("readable by group or others"),
        "error should explain the permission problem, got: {stderr}"
    );
    Ok(())
}

/// The config file must be readable only by its owner.
#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_server_starts_with_token_from_config_file() -> TestResult {
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let token = "config-file-token";

    // Declared before the process guard so the config file outlives the server.
    let config_file = write_config(&addr, temp_vol.volume.path(), Some(token), 0o600)?;

    let mut server = spawn_server(
        &["start", "--config", &config_file.path().to_string_lossy()],
        None,
    )?;

    wait_for_server(&addr).await;

    let mut client = GeoScribeClient::connect(addr.clone(), token.to_string()).await?;
    let status = client.status().await?;
    assert!(
        status.contains(&format!("Addr: {addr}")),
        "server should report the address from the config file, got: {status}"
    );

    server.shutdown().await;
    Ok(())
}
