//! Explicit provisioning. The application role never applies DDL on startup.
use crate::OpenError;
use sqlx::{Connection, PgConnection, PgPool};
pub const DDL: &str = concat!(
    include_str!("../../../db/schema/01_spaces.sql"),
    "\n",
    include_str!("../../../db/schema/02_work.sql"),
    "\n",
    include_str!("../../../db/schema/03_messages.sql"),
    "\n",
    include_str!("../../../db/schema/04_tools.sql"),
    "\n",
    include_str!("../../../db/schema/05_lifecycle.sql"),
    "\n",
    include_str!("../../../db/schema/06_search.sql"),
    "\n",
    include_str!("../../../db/schema/07_events.sql"),
    "\n",
    include_str!("../../../db/schema/08_audience.sql")
);
pub async fn init(url: &str) -> Result<(), OpenError> {
    let mut conn = PgConnection::connect(url).await?;
    let mut tx = conn.begin().await?;
    sqlx::raw_sql(DDL).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
pub async fn verify(url: &str) -> Result<(), OpenError> {
    let pool = PgPool::connect(url).await?;
    check(&pool).await
}
/// Check the supplied search path and runtime privileges without taking DDL locks.
pub(crate) async fn check(pool: &PgPool) -> Result<(), OpenError> {
    let names = |prefix: &str| {
        DDL.lines()
            .filter_map(|line| line.strip_prefix(prefix)?.split_whitespace().next())
            .collect::<Vec<_>>()
    };
    let tables = names("CREATE TABLE ");
    let mut indexes = names("CREATE INDEX ");
    indexes.extend(names("CREATE UNIQUE INDEX "));
    let ok: bool = sqlx::query_scalar(
        "SELECT
           NOT pg_is_in_recovery() AND current_setting('transaction_read_only')='off'
           AND current_setting('server_encoding')='UTF8'
           AND NOT EXISTS (
             SELECT FROM unnest($1::text[]) name
             LEFT JOIN pg_class c ON c.oid=to_regclass(name) AND c.relkind='r'
             WHERE c.oid IS NULL OR NOT (
               has_table_privilege(c.oid,'SELECT') AND has_table_privilege(c.oid,'INSERT')
               AND has_table_privilege(c.oid,'UPDATE') AND has_table_privilege(c.oid,'DELETE')))
           AND NOT EXISTS (
             SELECT FROM unnest($2::text[]) name
             LEFT JOIN pg_index i ON i.indexrelid=to_regclass(name)
             WHERE i.indisvalid IS NOT TRUE)
           AND NOT EXISTS (
             SELECT FROM unnest($3::text[]) name
             WHERE NOT EXISTS (SELECT FROM pg_trigger t WHERE t.tgname=name
               AND t.tgenabled IN ('O','A') AND pg_table_is_visible(t.tgrelid)))
           AND NOT EXISTS (
             SELECT FROM pg_class c JOIN pg_depend d ON c.oid=d.objid
             WHERE c.relkind='S' AND d.classid='pg_class'::regclass
               AND d.refclassid='pg_class'::regclass AND d.deptype='i'
               AND d.refobjid IN (SELECT to_regclass(n) FROM unnest($1::text[]) n)
               AND NOT has_sequence_privilege(CASE WHEN c.relkind='S' THEN c.oid END,'USAGE'))
           AND has_sequence_privilege('session_revision','USAGE')
           AND has_table_privilege('dispatch_spaces','SELECT')
           AND has_table_privilege('readable_attachments','SELECT')
           AND has_function_privilege('window_audience(windows)','EXECUTE')
           AND EXISTS (SELECT FROM pg_attribute WHERE attrelid=to_regclass('schedule_fires') AND attname='memory_paths' AND NOT attisdropped)
           AND EXISTS (SELECT FROM pg_attribute WHERE attrelid=to_regclass('event_deliveries') AND attname='memory_paths' AND NOT attisdropped)
           AND has_function_privilege('window_visible(text,text)','EXECUTE')
           AND has_function_privilege('sender_blocked(text,text)','EXECUTE')
           AND has_function_privilege('schedule_visible(schedules,text)','EXECUTE')
           AND has_function_privilege('event_fields(json)','EXECUTE')
           AND has_function_privilege('search_pairs(text)','EXECUTE')
           AND has_function_privilege('memory_terms(text,text,jsonb,text)','EXECUTE')",
    )
    .bind(tables)
    .bind(indexes)
    .bind(names("CREATE TRIGGER "))
    .fetch_one(pool)
    .await?;
    if !ok {
        return Err(OpenError::Schema);
    }
    Ok(())
}
