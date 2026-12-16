//! Read-only local SFTP server for manual and acceptance testing of the SFTP provider on hosts
//! without `sshd` (no root needed).
//!
//! ```sh
//! cargo run -p explorer-remote --example sftp_fixture_server -- <root dir> [port] [user] [password]
//! ```
//!
//! Defaults: port 2222, user `se`, password `se-test`. Binds 127.0.0.1 only. The host key is
//! generated per run, so the app asks to trust a new fingerprint each time.

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use russh::{
    Channel, ChannelId,
    keys::{Algorithm, PrivateKey},
    server::{Auth, Msg, Server as _, Session},
};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use tokio::sync::Mutex;

#[derive(Clone)]
struct Fixture {
    root: Arc<PathBuf>,
    user: Arc<String>,
    password: Arc<String>,
}

impl russh::server::Server for Fixture {
    type Handler = SshSession;

    fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
        SshSession {
            fixture: self.clone(),
            channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

struct SshSession {
    fixture: Fixture,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

#[async_trait]
impl russh::server::Handler for SshSession {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(
            if user == *self.fixture.user && password == *self.fixture.password {
                Auth::Accept
            } else {
                Auth::Reject {
                    proceed_with_methods: None,
                }
            },
        )
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        _: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        Ok(true)
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let _ = session.close(channel);
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let channel = self.channels.lock().await.remove(&channel_id);
        match (name, channel) {
            ("sftp", Some(channel)) => {
                let _ = session.channel_success(channel_id);
                let sftp = SftpSession {
                    root: Arc::clone(&self.fixture.root),
                    handles: HashMap::new(),
                    next: 1,
                };
                tokio::spawn(russh_sftp::server::run(channel.into_stream(), sftp));
            }
            _ => {
                let _ = session.channel_failure(channel_id);
            }
        }
        Ok(())
    }
}

enum OpenHandle {
    Directory(Option<Vec<File>>),
    File(PathBuf),
}

struct SftpSession {
    root: Arc<PathBuf>,
    handles: HashMap<String, OpenHandle>,
    next: u64,
}

impl SftpSession {
    /// Maps an absolute SFTP path onto the fixture root, refusing `..` escapes.
    fn local(&self, path: &str) -> Result<PathBuf, StatusCode> {
        let mut local = (*self.root).clone();
        for component in Path::new(path).components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(part) => local.push(part),
                Component::ParentDir | Component::Prefix(_) => {
                    return Err(StatusCode::PermissionDenied);
                }
            }
        }
        Ok(local)
    }

    fn normalized(path: &str) -> String {
        let mut parts = Vec::new();
        for component in Path::new(path).components() {
            match component {
                Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
                Component::ParentDir => {
                    parts.pop();
                }
                _ => {}
            }
        }
        format!("/{}", parts.join("/"))
    }

    fn attrs(path: &Path) -> Result<FileAttributes, StatusCode> {
        std::fs::metadata(path)
            .map(|metadata| FileAttributes::from(&metadata))
            .map_err(|_| StatusCode::NoSuchFile)
    }

    fn handle(&mut self, handle: OpenHandle) -> String {
        let name = format!("h{}", self.next);
        self.next += 1;
        self.handles.insert(name.clone(), handle);
        name
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

impl russh_sftp::server::Handler for SftpSession {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![File::dummy(Self::normalized(&path))],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let attrs = Self::attrs(&self.local(&path)?)?;
        Ok(Attrs { id, attrs })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let local = self.local(&path)?;
        let metadata = std::fs::symlink_metadata(&local).map_err(|_| StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&metadata),
        })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        match self.handles.get(&handle) {
            Some(OpenHandle::File(path)) => Ok(Attrs {
                id,
                attrs: Self::attrs(path)?,
            }),
            _ => Err(StatusCode::Failure),
        }
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let local = self.local(&path)?;
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&local).map_err(|_| StatusCode::NoSuchFile)? {
            let entry = entry.map_err(|_| StatusCode::Failure)?;
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            files.push(File::new(
                entry.file_name().to_string_lossy().into_owned(),
                FileAttributes::from(&metadata),
            ));
        }
        let handle = self.handle(OpenHandle::Directory(Some(files)));
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        match self.handles.get_mut(&handle) {
            Some(OpenHandle::Directory(files)) => match files.take() {
                Some(files) if !files.is_empty() => Ok(Name { id, files }),
                _ => Err(StatusCode::Eof),
            },
            _ => Err(StatusCode::Failure),
        }
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        if flags.intersects(
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::APPEND,
        ) {
            return Err(StatusCode::PermissionDenied);
        }
        let local = self.local(&filename)?;
        if !local.is_file() {
            return Err(StatusCode::NoSuchFile);
        }
        let handle = self.handle(OpenHandle::File(local));
        Ok(Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        use std::io::{Read as _, Seek as _, SeekFrom};
        let Some(OpenHandle::File(path)) = self.handles.get(&handle) else {
            return Err(StatusCode::Failure);
        };
        let mut file = std::fs::File::open(path).map_err(|_| StatusCode::Failure)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        let mut data = vec![0; len.min(256 * 1024) as usize];
        let read = file.read(&mut data).map_err(|_| StatusCode::Failure)?;
        if read == 0 {
            return Err(StatusCode::Eof);
        }
        data.truncate(read);
        Ok(Data { id, data })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(ok(id))
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let root = PathBuf::from(
        arguments
            .next()
            .ok_or_else(|| anyhow::anyhow!("usage: <root> [port] [user] [password]"))?,
    )
    .canonicalize()?;
    let port: u16 = arguments.next().map_or(Ok(2222), |value| value.parse())?;
    let user = arguments.next().unwrap_or_else(|| "se".into());
    let password = arguments.next().unwrap_or_else(|| "se-test".into());
    let key = PrivateKey::random(
        &mut russh::keys::ssh_key::rand_core::OsRng,
        Algorithm::Ed25519,
    )?;
    println!(
        "sftp fixture: sftp://{user}@127.0.0.1:{port}/ -> {} (host key {})",
        root.display(),
        key.public_key().fingerprint(russh::keys::HashAlg::Sha256)
    );
    let config = russh::server::Config {
        keys: vec![key],
        auth_rejection_time: std::time::Duration::from_millis(200),
        ..Default::default()
    };
    let mut fixture = Fixture {
        root: Arc::new(root),
        user: Arc::new(user),
        password: Arc::new(password),
    };
    fixture
        .run_on_address(Arc::new(config), ("127.0.0.1", port))
        .await?;
    Ok(())
}
