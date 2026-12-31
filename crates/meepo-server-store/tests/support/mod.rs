//! One private schema per case. Never fall back to the deployment URL.
#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]
use sqlx::{Connection, PgConnection, PgPool};

pub struct TestDb {
    pub url: String,
    pub pool: PgPool,
    schema: String,
}
impl TestDb {
    pub async fn bind(&self, space: &str, id: &str) {
        sqlx::query(r#"INSERT INTO channels(id,kind,name,app_id,app_secret,space_id,allowed_open_ids,bound_chat_ids,updated_at) VALUES($1,'feishu','Test','app',''::bytea,$2,'[]','["oc_1","chat"]',0)"#).bind(id).bind(space).execute(&self.pool).await.unwrap();
    }
    pub async fn new() -> Self {
        let base = std::env::var("MEEPO_TEST_DATABASE_URL")
            .expect("set MEEPO_TEST_DATABASE_URL to a disposable meepo_test database");
        let mut admin = PgConnection::connect(&base).await.unwrap();
        let name: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&mut admin)
            .await
            .unwrap();
        assert_eq!(name, "meepo_test");
        let schema: String =
            sqlx::query_scalar("SELECT 'case_'||replace(gen_random_uuid()::text,'-','')")
                .fetch_one(&mut admin)
                .await
                .unwrap();
        let sep = if base.contains('?') { '&' } else { '?' };
        let url = format!("{base}{sep}options[search_path]={schema}");
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&mut admin)
            .await
            .unwrap();
        meepo_server_store::schema::init(&url).await.unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        Self { url, pool, schema }
    }
}
impl Drop for TestDb {
    fn drop(&mut self) {
        let schema = self.schema.clone();
        let url = self.url.clone();
        // The calling test may use a single-threaded runtime.
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let mut c = PgConnection::connect(&url).await.unwrap();
                    sqlx::query("SET lock_timeout='2s'")
                        .execute(&mut c)
                        .await
                        .unwrap();
                    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
                        .execute(&mut c)
                        .await
                        .unwrap();
                });
        })
        .join();
    }
}
