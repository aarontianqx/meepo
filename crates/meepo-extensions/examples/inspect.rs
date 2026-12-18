//! Validate a deployment file offline from the running server. Optional invocation via stdin.
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected a configuration path")?;
    let config = meepo_extensions::Config::parse(&std::fs::read_to_string(&path)?)?;
    let exports = config
        .load(Path::new(&path).parent().ok_or("missing directory")?, true)
        .await?;
    let requested = args.next();
    for export in exports {
        println!(
            "{} {} {}",
            export.installation, export.spec.name, export.digest
        );
        if requested.as_deref() == Some(&export.spec.name) {
            let data: serde_json::Value = serde_json::from_reader(std::io::stdin())?;
            let value = export
                .invoke("inspect", data, None, CancellationToken::new())
                .await?;
            println!("Validated {} bytes", value.to_string().len());
        }
    }
    Ok(())
}
