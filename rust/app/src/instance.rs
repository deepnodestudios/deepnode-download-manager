//! Tek kopya: ikinci açılış, komut satırını çalışan uygulamaya iletip kapanır.

#[cfg(windows)]
mod imp {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::io::Write;
    use std::path::Path;
    use std::time::Duration;

    use tokio::io::AsyncReadExt;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use tokio::runtime::Runtime;

    pub struct Instance {
        name: String,
        first: NamedPipeServer,
    }

    /// `None`: uygulama zaten açık. Kullanıcı klasörüne bağlıdır; testler gerçek uygulamayla karışmaz.
    pub fn claim(rt: &Runtime, home: &Path, args: &[String]) -> Option<Instance> {
        let mut hash = DefaultHasher::new();
        home.hash(&mut hash);
        let name = format!(r"\\.\pipe\deepnode-ddm-{:x}", hash.finish());
        let _runtime = rt.enter();
        for _ in 0..20 {
            if let Ok(first) = ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create(&name) {
                return Some(Instance { name, first });
            }
            crate::win::allow_foreground();
            if let Ok(mut pipe) = std::fs::OpenOptions::new().write(true).open(&name) {
                let _ = pipe.write_all(&serde_json::to_vec(args).unwrap_or_default());
                return None;
            }
            std::thread::sleep(Duration::from_millis(100)); // öteki kopya tam şu an meşgul ya da kapanıyor
        }
        None
    }

    impl Instance {
        /// Sonraki açılışların komut satırlarını dinler.
        pub async fn listen(self, received: impl Fn(Vec<String>) + Send + 'static) {
            let mut pipe = self.first;
            loop {
                if pipe.connect().await.is_ok() {
                    let mut data = vec![];
                    let _ = tokio::time::timeout(Duration::from_secs(2), (&mut pipe).take(64 * 1024).read_to_end(&mut data)).await;
                    if let Ok(args) = serde_json::from_slice(&data) {
                        received(args);
                    }
                }
                pipe = match ServerOptions::new().reject_remote_clients(true).create(&self.name) {
                    Ok(pipe) => pipe,
                    Err(e) => return log::error!("ikinci açılışlar dinlenemiyor: {e}"),
                };
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;
    use tokio::runtime::Runtime;

    pub struct Instance {
        path: PathBuf,
        listener: UnixListener,
    }

    pub fn claim(rt: &Runtime, home: &Path, args: &[String]) -> Option<Instance> {
        let mut hash = DefaultHasher::new();
        home.hash(&mut hash);
        // Kısa geçici yol: macOS'ta Unix soket yolu en çok 104 bayt olabilir.
        let path = std::env::temp_dir().join(format!("deepnode-ddm-{:x}.sock", hash.finish()));
        let _runtime = rt.enter();
        for _ in 0..20 {
            if let Ok(mut stream) = UnixStream::connect(&path) {
                let _ = stream.write_all(&serde_json::to_vec(args).unwrap_or_default());
                return None;
            }
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            if let Ok(listener) = UnixListener::bind(&path) {
                return Some(Instance { path, listener });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    }

    impl Instance {
        pub async fn listen(self, received: impl Fn(Vec<String>) + Send + 'static) {
            loop {
                match self.listener.accept().await {
                    Ok((mut stream, _)) => {
                        let mut data = vec![];
                        let _ = tokio::time::timeout(Duration::from_secs(2), (&mut stream).take(64 * 1024).read_to_end(&mut data)).await;
                        if let Ok(args) = serde_json::from_slice(&data) {
                            received(args);
                        }
                    }
                    Err(e) => {
                        log::error!("ikinci açılışlar dinlenemiyor: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub use imp::{claim, Instance};
