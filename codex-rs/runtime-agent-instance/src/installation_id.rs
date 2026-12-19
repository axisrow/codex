use std::fs::File;
use std::fs::OpenOptions;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result;
use std::io::Seek;
use std::io::Write;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use codex_utils_absolute_path::AbsolutePathBuf;
use uuid::Uuid;

const INSTALLATION_ID_FILENAME: &str = "installation_id";

pub async fn resolve_installation_id(codex_home: &AbsolutePathBuf) -> Result<String> {
    let codex_home = codex_home.clone();
    tokio::task::spawn_blocking(move || {
        let path = codex_home.join(INSTALLATION_ID_FILENAME);
        let context = |operation: &str, err: Error| {
            Error::new(
                err.kind(),
                format!("failed to {operation} {}: {err}", path.display()),
            )
        };
        let read_id = |file: &mut File| -> Result<Option<String>> {
            let mut contents = String::new();
            file.read_to_string(&mut contents)
                .map_err(|err| context("read", err))?;
            Ok(Uuid::parse_str(contents.trim())
                .ok()
                .map(|id| id.to_string()))
        };

        match File::open(&path) {
            Ok(mut file) => {
                file.lock_shared()
                    .map_err(|err| context("lock for reading", err))?;
                if let Some(id) = read_id(&mut file)? {
                    return Ok(id);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                std::fs::create_dir_all(&codex_home)
                    .map_err(|err| context("create parent directory for", err))?;
            }
            Err(err) => return Err(context("open for reading", err)),
        }

        // Another process may have initialized the ID since we dropped the shared lock.
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        options.mode(0o644);
        let mut file = options
            .open(&path)
            .map_err(|err| context("open for writing", err))?;
        file.lock()
            .map_err(|err| context("lock for writing", err))?;
        if let Some(id) = read_id(&mut file)? {
            return Ok(id);
        }

        let installation_id = Uuid::new_v4().to_string();
        file.rewind().map_err(|err| context("rewind", err))?;
        file.set_len(0).map_err(|err| context("truncate", err))?;
        file.write_all(installation_id.as_bytes())
            .map_err(|err| context("write", err))?;
        file.flush().map_err(|err| context("flush", err))?;
        file.sync_all().map_err(|err| context("sync", err))?;
        Ok(installation_id)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::INSTALLATION_ID_FILENAME;
    use super::resolve_installation_id;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use uuid::Uuid;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn resolve_installation_id_generates_and_persists_uuid() {
        let codex_home = TempDir::new().expect("create temp dir");
        let codex_home_abs = AbsolutePathBuf::from_absolute_path(codex_home.path())
            .expect("absolute temporary directory");
        let persisted_path = codex_home.path().join(INSTALLATION_ID_FILENAME);

        let installation_id = resolve_installation_id(&codex_home_abs)
            .await
            .expect("resolve installation id");

        assert_eq!(
            std::fs::read_to_string(&persisted_path).expect("read persisted installation id"),
            installation_id
        );
        assert!(Uuid::parse_str(&installation_id).is_ok());

        #[cfg(unix)]
        {
            let mode = std::fs::metadata(&persisted_path)
                .expect("read installation id metadata")
                .permissions()
                .mode()
                & 0o777;
            // The process umask can withhold group or other read access.
            assert_eq!(mode & 0o600, 0o600);
            assert_eq!(mode & !0o644, 0);
        }
    }

    #[tokio::test]
    async fn resolve_installation_id_reuses_existing_uuid() {
        let codex_home = TempDir::new().expect("create temp dir");
        let codex_home_abs = AbsolutePathBuf::from_absolute_path(codex_home.path())
            .expect("absolute temporary directory");
        let existing = Uuid::new_v4().to_string().to_uppercase();
        std::fs::write(
            codex_home.path().join(INSTALLATION_ID_FILENAME),
            existing.clone(),
        )
        .expect("write installation id");

        #[cfg(unix)]
        let reader = {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(codex_home.path().join(INSTALLATION_ID_FILENAME))
                .expect("open existing ID");
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .expect("set existing permissions");
            file.lock_shared().expect("share existing ID");
            file
        };
        let resolved = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            resolve_installation_id(&codex_home_abs),
        )
        .await
        .expect("valid ID readers must not serialize")
        .expect("resolve installation id");

        assert_eq!(
            resolved,
            Uuid::parse_str(existing.as_str())
                .expect("parse existing installation id")
                .to_string()
        );
        #[cfg(unix)]
        assert_eq!(
            reader
                .metadata()
                .expect("read installation id metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reuses_read_only_id_without_changing_the_file() {
        let home = TempDir::new().expect("create temp dir");
        let root = AbsolutePathBuf::from_absolute_path(home.path()).expect("absolute home");
        let path = home.path().join(INSTALLATION_ID_FILENAME);
        let id = Uuid::new_v4().to_string();
        let contents = format!("{id}\n");
        std::fs::write(&path, &contents).expect("write ID");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400))
            .expect("make ID read-only");

        assert_eq!(resolve_installation_id(&root).await.expect("reuse ID"), id);
        assert_eq!(std::fs::read_to_string(&path).expect("read ID"), contents);
        assert_eq!(
            path.metadata().expect("stat ID").permissions().mode() & 0o777,
            0o400
        );
    }

    #[tokio::test]
    async fn concurrent_initializers_share_one_persisted_id() {
        let home = TempDir::new().expect("create temp dir");
        let root =
            AbsolutePathBuf::from_absolute_path(home.path().join("new")).expect("absolute home");
        let (first, second) = tokio::try_join!(
            resolve_installation_id(&root),
            resolve_installation_id(&root),
        )
        .expect("resolve both IDs");
        assert_eq!(first, second);
        assert_eq!(
            std::fs::read_to_string(root.join(INSTALLATION_ID_FILENAME)).expect("read ID"),
            first
        );
    }

    #[tokio::test]
    async fn read_error_identifies_file_without_replacing_it() {
        let home = TempDir::new().expect("create temp dir");
        let root = AbsolutePathBuf::from_absolute_path(home.path()).expect("absolute home");
        let path = home.path().join(INSTALLATION_ID_FILENAME);
        std::fs::write(&path, [0xff]).expect("write non-UTF-8 data");

        let err = resolve_installation_id(&root)
            .await
            .expect_err("read must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("failed to read"));
        assert!(err.to_string().contains(INSTALLATION_ID_FILENAME));
        assert_eq!(std::fs::read(path).expect("read original bytes"), [0xff]);
    }

    #[tokio::test]
    async fn resolve_installation_id_rewrites_invalid_file_contents() {
        let codex_home = TempDir::new().expect("create temp dir");
        let codex_home_abs = AbsolutePathBuf::from_absolute_path(codex_home.path())
            .expect("absolute temporary directory");
        std::fs::write(
            codex_home.path().join(INSTALLATION_ID_FILENAME),
            "not-a-uuid",
        )
        .expect("write invalid installation id");

        let resolved = resolve_installation_id(&codex_home_abs)
            .await
            .expect("resolve installation id");

        assert!(Uuid::parse_str(&resolved).is_ok());
        assert_eq!(
            std::fs::read_to_string(codex_home.path().join(INSTALLATION_ID_FILENAME))
                .expect("read rewritten installation id"),
            resolved
        );
    }
}
