//! Single-use metadata reader. No connection URLs or SQL supplied by callers.
use serde::Deserialize;
use sqlx::{
    Connection, MySqlConnection, PgConnection, SqliteConnection,
    mysql::{MySqlConnectOptions, MySqlSslMode},
    postgres::{PgConnectOptions, PgSslMode},
    sqlite::SqliteConnectOptions,
};
use std::{
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

#[derive(Deserialize)]
#[serde(tag = "engine", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Sqlite {
        path: String,
    },
    Server {
        driver: Driver,
        host: String,
        port: u16,
        database: String,
        user: String,
        password: String,
        ca: Option<String>,
    },
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Driver {
    Postgres,
    Mysql,
}
type Column = (String, String, String, String);
const SQLITE: &str = "SELECT 'main',m.name,x.name,substr(x.type,1,128)
FROM pragma_table_list AS m JOIN pragma_table_xinfo(m.name,'main') AS x
WHERE m.schema='main' AND m.type='table' AND m.name NOT GLOB 'sqlite_*'
ORDER BY m.name,x.cid LIMIT 2049";
const POSTGRES: &str = "SELECT table_schema::text,table_name::text,column_name::text,data_type::text
FROM information_schema.columns WHERE table_schema NOT IN ('pg_catalog','information_schema')
AND table_schema NOT LIKE 'pg!_%' ESCAPE '!'
ORDER BY table_schema,table_name,ordinal_position LIMIT 2049";
const MYSQL: &str = "SELECT TABLE_SCHEMA,TABLE_NAME,COLUMN_NAME,DATA_TYPE FROM information_schema.COLUMNS
WHERE TABLE_SCHEMA=DATABASE() ORDER BY TABLE_NAME,ORDINAL_POSITION LIMIT 2049";

fn safe(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && !s.chars().any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn validate_copy(path: &str) -> Result<(), &'static str> {
    let file = Path::new(path);
    if !file.is_absolute()
        || path.starts_with("\\\\")
        || path.starts_with("//")
        || !file.is_file()
        || file.is_symlink()
        || !safe(path)
    {
        return Err("file");
    }
    for suffix in ["-wal", "-journal"] {
        match std::fs::metadata(format!("{path}{suffix}")) {
            Ok(meta) if meta.len() == 0 => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err("journal"),
        }
    }
    Ok(())
}

async fn inspect(request: Request) -> Result<Vec<Column>, &'static str> {
    let rows: Vec<Column> = match request {
        Request::Sqlite { path } => {
            validate_copy(&path)?;
            let opts = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(false)
                .read_only(true)
                .immutable(true)
                .pragma("trusted_schema", "OFF")
                .pragma("query_only", "ON")
                .pragma("temp_store", "MEMORY");
            let mut conn = SqliteConnection::connect_with(&opts).await.map_err(|_| "file")?;
            let rows = sqlx::query_as(SQLITE).fetch_all(&mut conn).await.map_err(|_| "query")?;
            validate_copy(&path)?;
            rows
        }
        Request::Server { driver, host, port, database, user, password, ca } => {
            if !safe(&host)
                || host.len() > 253
                || !host.bytes().all(|c| c.is_ascii_alphanumeric() || b".-:".contains(&c))
                || port == 0
                || !safe(&database)
                || !safe(&user)
                || password.len() > 4096
                || password.contains('\0')
                || ca.as_ref().is_some_and(|v| {
                    v.len() > 16384
                        || !v.trim_start().starts_with("-----BEGIN CERTIFICATE-----")
                        || v.contains("PRIVATE KEY")
                })
            {
                return Err("parameters");
            }
            match driver {
                Driver::Postgres => {
                    let opts = PgConnectOptions::new_without_pgpass()
                        .host(&host)
                        .port(port)
                        .username(&user)
                        .password(&password)
                        .database(&database)
                        .options([
                            ("default_transaction_read_only", "on"),
                            ("statement_timeout", "5000"),
                            ("search_path", "pg_catalog"),
                        ])
                        .ssl_mode(PgSslMode::VerifyFull);
                    let opts =
                        if let Some(ca) = ca { opts.ssl_root_cert_from_pem(ca.into_bytes()) } else { opts };
                    let mut conn = PgConnection::connect_with(&opts).await.map_err(|_| "connect")?;
                    sqlx::query_as(POSTGRES).fetch_all(&mut conn).await.map_err(|_| "query")?
                }
                Driver::Mysql => {
                    let opts = MySqlConnectOptions::new()
                        .host(&host)
                        .port(port)
                        .username(&user)
                        .password(&password)
                        .database(&database)
                        .ssl_mode(MySqlSslMode::VerifyIdentity);
                    let opts = if let Some(ca) = ca { opts.ssl_ca_from_pem(ca.into_bytes()) } else { opts };
                    let mut conn = MySqlConnection::connect_with(&opts).await.map_err(|_| "connect")?;
                    sqlx::raw_sql("START TRANSACTION READ ONLY")
                        .execute(&mut conn)
                        .await
                        .map_err(|_| "query")?;
                    sqlx::query_as(MYSQL).fetch_all(&mut conn).await.map_err(|_| "query")?
                }
            }
        }
    };
    if rows.len() > 2048 {
        return Err("limit");
    }
    if !rows.iter().all(|(schema, table, col, kind)| {
        safe(schema) && safe(table) && safe(col) && (kind.is_empty() || safe(kind))
    }) {
        return Err("identifiers");
    }
    Ok(rows)
}

fn run() -> Result<Vec<u8>, &'static str> {
    let mut data = Vec::new();
    io::stdin().take(32769).read_to_end(&mut data).map_err(|_| "parameters")?;
    if data.len() > 32768 {
        return Err("parameters");
    }
    let req = serde_json::from_slice(&data).map_err(|_| "parameters")?;
    let runtime =
        tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| "runtime")?;
    let rows = runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), inspect(req)).await })
        .map_err(|_| "timeout")??;
    let out = serde_json::to_vec(&rows).map_err(|_| "encoding")?;
    if out.len() > 512 * 1024 {
        return Err("limit");
    }
    Ok(out)
}

fn main() {
    match run() {
        Ok(out) => io::stdout().write_all(&out).unwrap_or_default(),
        Err(reason) => {
            eprintln!("{reason}");
            std::process::exit(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_custom_query_or_plaintext_override() {
        for req in [
            r#"{"engine":"sqlite","path":"db","sql":"SELECT 1"}"#,
            r#"{"engine":"server","driver":"postgres","local_plaintext":true,"database":"db","user":"u","password":"p","host":"localhost","port":5432}"#,
        ] {
            assert!(serde_json::from_str::<Request>(req).is_err());
        }
    }

    #[test]
    fn metadata_only_immutable_copy() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("closed copy.db");
        let path = file.to_str().unwrap().to_owned();
        let request = || Request::Sqlite { path: path.clone() };
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
 assert!(inspect(request()).await.is_err());
 assert!(!file.exists());
 let opts=SqliteConnectOptions::new().filename(&file).create_if_missing(true);
 let mut conn=SqliteConnection::connect_with(&opts).await.unwrap();
 sqlx::raw_sql("CREATE TABLE sample(id INTEGER PRIMARY KEY, title TEXT DEFAULT 'sensitive'); INSERT INTO sample VALUES(42,'private'); CREATE VIEW visible AS SELECT * FROM sample;").execute(&mut conn).await.unwrap();
 conn.close().await.unwrap();
 let before=std::fs::read(&file).unwrap();
 let rows=inspect(request()).await.unwrap();
 assert_eq!(serde_json::to_value(rows).unwrap(),serde_json::json!([["main","sample","id","INTEGER"],["main","sample","title","TEXT"]]));
 assert_eq!(std::fs::read(&file).unwrap(),before);
 assert_eq!(std::fs::read_dir(root.path()).unwrap().count(),1);
 std::fs::write(format!("{path}-wal"),"active").unwrap();
 assert_eq!(inspect(request()).await.unwrap_err(),"journal");
 });
    }
}
