//! Arayüzsüz çekirdek: `rust/tests/smoke.mjs` bunu geçici bir kullanıcı klasörüyle çalıştırır.

fn main() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let home = ddm_core::storage::home_dir();
    let core = ddm_core::Core::new(&home, home.join("bin"), rt.handle().clone());
    let mut events = core.subscribe();
    let port = std::env::var("DN_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5210);
    core.start_services(port, true);
    rt.block_on(async {
        loop {
            match events.recv().await {
                Ok(ddm_core::AppEvent::ServerReady(port)) => println!("Backend running on http://127.0.0.1:{port}"),
                Ok(event) => println!("{event:?}"),
                Err(e) => {
                    println!("events: {e:?}");
                    return;
                }
            }
        }
    });
}
