// SPDX-License-Identifier: AGPL-3.0-only
use std::{env, path::Path, time::SystemTime};
use tokio_postgres::{Client, Config, NoTls};

pub fn name(prefix: &str) -> String {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}_{}_{stamp}", std::process::id())
}

pub fn config() -> Config {
    let required = |key| {
        env::var(key)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| panic!("{key} required for isolated PostgreSQL tests"))
    };
    let host = required("PGHOST");
    let mut config = Config::new();
    if Path::new(&host).is_absolute() {
        config.host_path(&host);
    } else {
        config.host(&host);
    }
    config
        .user(required("PGUSER"))
        .dbname(required("PGDATABASE"));
    if let Ok(port) = env::var("PGPORT") {
        config.port(port.parse().expect("invalid PGPORT"));
    }
    if let Ok(password) = env::var("PGPASSWORD") {
        config.password(password);
    }
    config
}

pub async fn client() -> Client {
    let (client, driver) = config()
        .connect(NoTls)
        .await
        .expect("isolated database unavailable");
    tokio::spawn(driver);
    let row = client
        .query_one(
            "SELECT current_setting('server_version_num')::integer / 10000,
         current_setting('fsync'), current_setting('synchronous_commit'),
         current_setting('full_page_writes')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i32>(0), 18);
    for i in 1..=3 {
        assert_eq!(row.get::<_, String>(i), "on");
    }
    client
}
