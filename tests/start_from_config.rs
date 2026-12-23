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
use std::time::Duration;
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

#[test(tokio::test)]
async fn test_start_fails_on_unknown_volume_entry_key() -> TestResult {
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let mut config_file = NamedTempFile::new()?;
    config_file.write_all(
        format!(
            "addr = \"{addr}\"\ntoken = \"t\"\n\n[[volumes]]\npath = \"{}\"\nbogus_key = \"x\"\n",
            temp_vol.volume.path().display()
        )
        .as_bytes(),
    )?;
    std::fs::set_permissions(config_file.path(), std::fs::Permissions::from_mode(0o600))?;
    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;
    assert!(
        !success,
        "server should refuse the unknown key; stderr: {stderr}"
    );
    assert!(
        stderr.contains("bogus_key"),
        "error should name the unknown key, got: {stderr}"
    );
    Ok(())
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

fn btrfs_volume_path(parent: &str, name: &str) -> std::path::PathBuf {
    std::path::Path::new("/var/lib/geoscribefs/btrfs")
        .join(parent)
        .join(name)
}

fn single_volume_path(vol: &temp_volume::TempVolumeGuard) -> [&str; 1] {
    [vol.volume
        .path()
        .to_str()
        .expect("temp volume path is valid UTF-8")]
}

fn write_config(
    addr: &str,
    volume_paths: &[&str],
    token: Option<&str>,
    mode: u32,
) -> Result<NamedTempFile, Box<dyn std::error::Error + Send + Sync>> {
    let mut config_file = NamedTempFile::new()?;
    let mut config = format!("addr = \"{addr}\"\n");
    if let Some(token) = token {
        config.push_str(&format!("token = \"{token}\"\n"));
    }
    for path in volume_paths {
        config.push_str(&format!("\n[[volumes]]\npath = \"{path}\"\n"));
    }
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
        &single_volume_path(&temp_vol),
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
    let config_file = write_config(&addr, &single_volume_path(&temp_vol), None, 0o600)?;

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
        &single_volume_path(&temp_vol),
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

async fn served_volume_status(
    volume_paths: &[&str],
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let addr = get_random_addr();
    let token = format!("{:x}", rand::random::<u64>());
    let config_file = write_config(&addr, volume_paths, Some(&token), 0o600)?;

    let mut server = spawn_server(
        &["start", "--config", &config_file.path().to_string_lossy()],
        None,
    )?;

    wait_for_server(&addr).await;

    let mut client = GeoScribeClient::connect(addr, token).await?;
    let status = client.status().await?;

    server.shutdown().await;
    Ok(status)
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_glob_volume_with_replicas_replicates_to_the_replica() -> TestResult {
    let parent = temp_volume::random_parent_segment();
    let owner_vol = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &parent, "vol_a");
    let replica_vol = temp_volume::create_temp_volume_named(FsBackend::Btrfs, "vol_a");
    let owner_path = owner_vol.volume.path().to_path_buf();

    let owner_addr = get_random_addr();
    let replica_addr = get_random_addr();
    let token = "glob-replica-token";

    let parent_glob = format!("{}/vol_*", owner_path.parent().unwrap().display());
    let mut owner_config = NamedTempFile::new()?;
    owner_config.write_all(
        format!(
            "addr = \"{owner_addr}\"\n\
             token = \"{token}\"\n\
             replication_interval = 1\n\
             \n\
             [[volumes]]\n\
             path = \"{parent_glob}\"\n\
             replicas = [\"{replica_addr}\"]\n",
        )
        .as_bytes(),
    )?;
    std::fs::set_permissions(owner_config.path(), std::fs::Permissions::from_mode(0o600))?;
    let replica_config = write_config(
        &replica_addr,
        &single_volume_path(&replica_vol),
        Some(token),
        0o600,
    )?;

    let mut replica = spawn_server(
        &[
            "start",
            "--config",
            &replica_config.path().to_string_lossy(),
        ],
        None,
    )?;
    let mut owner = spawn_server(
        &["start", "--config", &owner_config.path().to_string_lossy()],
        None,
    )?;

    wait_for_server(&owner_addr).await;
    wait_for_server(&replica_addr).await;

    std::fs::write(owner_path.join("hello.txt"), "Hello replica").unwrap();

    let mut replica_client = GeoScribeClient::connect(replica_addr, token.to_string()).await?;
    let mut snapshots = Vec::new();
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        snapshots = replica_client.list_snapshots("vol_a".to_string()).await?;
        if !snapshots.is_empty() {
            break;
        }
    }
    assert!(
        !snapshots.is_empty(),
        "replica should have received at least one snapshot, got: {snapshots:?}"
    );

    owner.shutdown().await;
    replica.shutdown().await;
    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_glob_volume_path_expands_to_every_match() -> TestResult {
    let segment = temp_volume::random_parent_segment();
    let vol_a = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &segment, "vol_a");
    let _vol_b = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &segment, "vol_b");

    let status = served_volume_status(&[&format!(
        "{}/vol_*",
        vol_a.volume.path().parent().unwrap().display()
    )])
    .await?;
    assert!(
        status.contains("- vol_a:") && status.contains("- vol_b:"),
        "both glob-matched volumes should be served, got: {status}"
    );

    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_glob_in_a_non_final_component_expands_across_matches() -> TestResult {
    let base = temp_volume::random_parent_segment();
    let _vol_a = temp_volume::create_temp_volume_named_under(
        FsBackend::Btrfs,
        &format!("{base}/one"),
        "vol",
    );
    let _vol_b = temp_volume::create_temp_volume_named_under(
        FsBackend::Btrfs,
        &format!("{base}/two"),
        "vol",
    );

    let status =
        served_volume_status(&[&format!("/var/lib/geoscribefs/btrfs/{base}/*/vol")]).await?;
    assert!(
        status.contains("- one/vol:") && status.contains("- two/vol:"),
        "both mid-glob-matched volumes should be served, got: {status}"
    );

    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_glob_spanning_parent_and_final_components_expands() -> TestResult {
    let base = temp_volume::random_parent_segment();
    let _vol_a = temp_volume::create_temp_volume_named_under(
        FsBackend::Btrfs,
        &format!("{base}/lib/x"),
        "vol_a",
    );
    let _vol_b = temp_volume::create_temp_volume_named_under(
        FsBackend::Btrfs,
        &format!("{base}/lib/y"),
        "vol_b",
    );

    let status =
        served_volume_status(&[&format!("/var/lib/geoscribefs/btrfs/{base}/lib/*/vol_*")]).await?;
    assert!(
        status.contains("- vol_a:") && status.contains("- vol_b:"),
        "both multi-component glob matches should be served, got: {status}"
    );

    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_glob_matching_nothing_starts_server() -> TestResult {
    let parent = std::path::Path::new("/var/lib/geoscribefs/btrfs")
        .join(temp_volume::random_parent_segment());
    std::fs::create_dir_all(&parent).unwrap();

    let status = served_volume_status(&[&format!("{}/vol_*", parent.display())]).await?;
    assert!(
        !status.contains("vol_"),
        "an empty glob match should serve no volume, got: {status}"
    );

    Ok(())
}

#[test(tokio::test)]
async fn test_start_fails_when_two_volume_entries_claim_the_same_directory() -> TestResult {
    let temp_vol = temp_volume::create_temp_volume(FsBackend::Btrfs);
    let addr = get_random_addr();
    let volume_path = temp_vol.volume.path().to_string_lossy().to_string();
    let config_file = write_config(&addr, &[&volume_path, &volume_path], Some("t"), 0o600)?;

    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;

    assert!(
        !success,
        "server should refuse the duplicated directory; stderr: {stderr}"
    );
    assert!(
        stderr.contains("duplicate volume path") && stderr.contains(&volume_path),
        "error should name the duplicated directory, got: {stderr}"
    );
    Ok(())
}

#[test(tokio::test)]
async fn test_start_fails_when_literal_and_glob_claim_the_same_directory() -> TestResult {
    let parent = temp_volume::random_parent_segment();
    let vol = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &parent, "vol_a");
    let volume_path = vol.volume.path().display().to_string();
    let glob = format!("{}/vol_*", vol.volume.path().parent().unwrap().display());
    let addr = get_random_addr();
    let config_file = write_config(&addr, &[&volume_path, &glob], Some("t"), 0o600)?;
    let (success, stderr) =
        run_server_to_completion(&["start", "--config", &config_file.path().to_string_lossy()])
            .await?;
    assert!(
        !success,
        "server should refuse the duplicate claim; stderr: {stderr}"
    );
    assert!(
        stderr.contains("duplicate volume path") && stderr.contains(&volume_path),
        "error should name the duplicated directory, got: {stderr}"
    );
    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_volumes_sharing_a_last_component_are_named_by_their_parent() -> TestResult {
    let parent_a = temp_volume::random_parent_segment();
    let parent_b = temp_volume::random_parent_segment();
    let _vol_a = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &parent_a, "vol");
    let _vol_b = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &parent_b, "vol");
    let vol_a_path = btrfs_volume_path(&parent_a, "vol").display().to_string();
    let vol_b_path = btrfs_volume_path(&parent_b, "vol").display().to_string();

    let status = served_volume_status(&[&vol_a_path, &vol_b_path]).await?;
    assert!(
        status.contains(&format!("- {parent_a}/vol:"))
            && status.contains(&format!("- {parent_b}/vol:")),
        "both volumes should be served under parent-qualified names, got: {status}"
    );

    Ok(())
}

#[test(tokio::test(flavor = "multi_thread", worker_threads = 2))]
async fn test_colliding_parents_give_names_that_recurse_upward() -> TestResult {
    let parent_a = format!("{}/x", temp_volume::random_parent_segment());
    let parent_b = format!("{}/x", temp_volume::random_parent_segment());
    let _vol_a = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &parent_a, "vol");
    let _vol_b = temp_volume::create_temp_volume_named_under(FsBackend::Btrfs, &parent_b, "vol");
    let vol_a_path = btrfs_volume_path(&parent_a, "vol").display().to_string();
    let vol_b_path = btrfs_volume_path(&parent_b, "vol").display().to_string();

    let status = served_volume_status(&[&vol_a_path, &vol_b_path]).await?;
    assert!(
        status.contains(&format!("- {parent_a}/vol:"))
            && status.contains(&format!("- {parent_b}/vol:")),
        "names should recurse through the colliding parent, got: {status}"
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
    let config_file = write_config(&addr, &single_volume_path(&temp_vol), Some(token), 0o600)?;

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
