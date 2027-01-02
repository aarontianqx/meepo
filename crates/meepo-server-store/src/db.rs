//! Each port operation owns one SQLx transaction, including its read snapshot.
//! Queries bind domain counters as BIGINT and range-check them on the way back.
pub(crate) use sqlx::Error;
use sqlx::{
    Arguments, ColumnIndex, Row as _, TypeInfo, ValueRef,
    postgres::{PgArguments, PgRow},
};
use tokio::sync::Mutex;
pub(crate) type Result<T> = std::result::Result<T, Error>;

pub(crate) trait Bind: Sync {
    fn add(&self, args: &mut PgArguments) -> Result<()>;
}
impl<T: Bind + ?Sized> Bind for &T {
    fn add(&self, args: &mut PgArguments) -> Result<()> {
        (*self).add(args)
    }
}
macro_rules! scalar {
    ($ty:ty, $cast:expr) => {
        impl Bind for $ty {
            fn add(&self, args: &mut PgArguments) -> Result<()> {
                args.add(($cast)(self)).map_err(Error::Encode)
            }
        }
        impl Bind for Option<$ty> {
            fn add(&self, args: &mut PgArguments) -> Result<()> {
                args.add(self.as_ref().map($cast)).map_err(Error::Encode)
            }
        }
    };
}
scalar!(String, String::as_str);
impl Bind for Option<&str> {
    fn add(&self, args: &mut PgArguments) -> Result<()> {
        args.add(*self).map_err(Error::Encode)
    }
}
impl Bind for Option<&String> {
    fn add(&self, args: &mut PgArguments) -> Result<()> {
        args.add(self.map(String::as_str)).map_err(Error::Encode)
    }
}
scalar!(Vec<u8>, Vec::as_slice);
scalar!(Vec<String>, Vec::as_slice);
scalar!(bool, |v: &bool| *v);
scalar!(i64, |v: &i64| *v);
scalar!(i32, |v: &i32| i64::from(*v));
scalar!(u32, |v: &u32| i64::from(*v));
impl Bind for str {
    fn add(&self, args: &mut PgArguments) -> Result<()> {
        args.add(self).map_err(Error::Encode)
    }
}
pub(crate) type Params<'a> = &'a [&'a dyn Bind];
macro_rules! params {
    ($($v:expr),* $(,)?) => { &[$(&$v as &dyn $crate::db::Bind),*] as $crate::db::Params<'_> };
}
pub(crate) use params;
fn arguments(params: Params<'_>) -> Result<PgArguments> {
    let mut args = PgArguments::default();
    for param in params {
        param.add(&mut args)?;
    }
    Ok(args)
}

pub(crate) struct Row(PgRow);
impl Row {
    pub fn get<I: ColumnIndex<PgRow>, T: Field>(&self, i: I) -> Result<T> {
        T::decode(&self.0, i.index(&self.0)?)
    }
}
pub(crate) trait Field: Sized {
    fn decode(row: &PgRow, i: usize) -> Result<Self>;
}
impl<T: Field> Field for Option<T> {
    fn decode(row: &PgRow, i: usize) -> Result<Self> {
        if row.try_get_raw(i)?.is_null() {
            Ok(None)
        } else {
            T::decode(row, i).map(Some)
        }
    }
}
impl Field for String {
    fn decode(row: &PgRow, i: usize) -> Result<Self> {
        if matches!(row.try_get_raw(i)?.type_info().name(), "JSONB" | "JSON") {
            return Ok(row
                .try_get::<sqlx::types::Json<Box<serde_json::value::RawValue>>, _>(i)?
                .0
                .to_string());
        }
        row.try_get(i)
    }
}
impl Field for Vec<String> {
    fn decode(row: &PgRow, i: usize) -> Result<Self> {
        row.try_get(i)
    }
}
impl Field for Vec<u8> {
    fn decode(row: &PgRow, i: usize) -> Result<Self> {
        row.try_get(i)
    }
}
impl Field for bool {
    fn decode(row: &PgRow, i: usize) -> Result<Self> {
        row.try_get(i)
    }
}
impl Field for i64 {
    fn decode(row: &PgRow, i: usize) -> Result<Self> {
        match row.try_get_raw(i)?.type_info().name() {
            "INT4" => row.try_get::<i32, _>(i).map(i64::from),
            _ => row.try_get(i),
        }
    }
}
macro_rules! unsigned {
    ($($ty:ty),*)=>{$(
        impl Field for $ty{
            fn decode(row:&PgRow,i:usize)->Result<Self>{
                Self::try_from(i64::decode(row,i)?).map_err(|e|Error::Decode(Box::new(e)))
            }
        }
    )*}
}
unsigned!(u8, u16, u32, u64, usize, i32);

pub(crate) trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>>;
}
impl<T> OptionalExtension<T> for Result<T> {
    fn optional(self) -> Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(Error::RowNotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub(crate) type Transaction = Connection;
pub(crate) struct Connection(pub Mutex<sqlx::Transaction<'static, sqlx::Postgres>>);
impl Connection {
    pub async fn execute(&self, sql: &str, params: Params<'_>) -> Result<u64> {
        Ok(sqlx::query_with(sql, arguments(params)?)
            .execute(&mut **self.0.lock().await)
            .await?
            .rows_affected())
    }
    pub async fn one<T>(
        &self,
        sql: &str,
        params: Params<'_>,
        map: impl FnOnce(&Row) -> Result<T>,
    ) -> Result<T> {
        let row = sqlx::query_with(sql, arguments(params)?)
            .fetch_one(&mut **self.0.lock().await)
            .await?;
        map(&Row(row))
    }
    pub fn statement(&self, sql: &str) -> Statement<'_> {
        Statement {
            db: self,
            sql: sql.into(),
        }
    }
}
pub(crate) struct Statement<'a> {
    db: &'a Connection,
    sql: String,
}
impl Statement<'_> {
    pub async fn one<T>(
        &self,
        params: Params<'_>,
        map: impl FnOnce(&Row) -> Result<T>,
    ) -> Result<T> {
        self.db.one(&self.sql, params, map).await
    }
    pub async fn execute(&self, params: Params<'_>) -> Result<u64> {
        self.db.execute(&self.sql, params).await
    }
    pub async fn visit(
        &self,
        params: Params<'_>,
        mut visit: impl FnMut(&Row) -> std::result::Result<(), crate::error::StoreError>,
    ) -> std::result::Result<(), crate::error::StoreError> {
        use futures::TryStreamExt;
        let mut db = self.db.0.lock().await;
        let mut rows = sqlx::query_with(&self.sql, arguments(params)?).fetch(&mut **db);
        while let Some(row) = rows.try_next().await? {
            visit(&Row(row))?;
        }
        Ok(())
    }
    pub async fn rows(&self, params: Params<'_>) -> Result<std::vec::IntoIter<Row>> {
        Ok(sqlx::query_with(&self.sql, arguments(params)?)
            .fetch_all(&mut **self.db.0.lock().await)
            .await?
            .into_iter()
            .map(Row)
            .collect::<Vec<_>>()
            .into_iter())
    }
    pub async fn map<T>(
        &self,
        params: Params<'_>,
        map: impl Fn(&Row) -> Result<T>,
    ) -> Result<std::vec::IntoIter<Result<T>>> {
        Ok(self
            .rows(params)
            .await?
            .map(|r| map(&r))
            .collect::<Vec<_>>()
            .into_iter())
    }
}
