//! Guest-side component bindings. The host validates all declarations independently.
use serde::Serialize;
use serde_json::Value;
pub mod bindings {
    wit_bindgen::generate!({
        path: "../wit",
        pub_export_macro: true,
        default_bindings_module: "meepo_plugin_sdk::bindings",
    });
}
pub use bindings::{Guest, export, request};

#[derive(Serialize)]
pub struct Declaration {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub trait Plugin {
    fn tools() -> Vec<Declaration>;
    fn invoke(name: &str, args: Value) -> Result<Value, String>;
}

pub struct Component<T>(std::marker::PhantomData<T>);

impl<T: Plugin> Guest for Component<T> {
    fn api_version() -> u32 {
        1
    }

    fn describe() -> String {
        serde_json::to_string(&T::tools()).unwrap_or_default()
    }

    fn call(name: String, args: String) -> Result<String, String> {
        let input = serde_json::from_str(&args).map_err(|_| "invalid_arguments")?;
        T::invoke(&name, input).map(|value| value.to_string())
    }
}
