use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

// Use sorted, relative names and normalized line endings across build hosts.
fn fingerprint(dir: &Path, hash: &mut Sha256) -> io::Result<()> {
    let mut files = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    files.sort_by_key(|entry| entry.file_name());
    for file in files {
        let path = file.path();
        let kind = file.file_type()?;
        if kind.is_dir() {
            hash.update(file.file_name().as_encoded_bytes());
            fingerprint(&path, hash)?;
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|x| x == "rs" || x == "toml" || x == "sql" || x == "md")
        {
            hash.update(file.file_name().as_encoded_bytes());
            hash.update(fs::read_to_string(path)?.replace("\r\n", "\n"));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
    let mut wire = Sha256::new();
    fingerprint(Path::new("src"), &mut wire)?;
    let revision = if let Some(head) = git(&["rev-parse", "--verify", "HEAD"]) {
        let mut refs = vec!["HEAD".to_owned()];
        refs.extend(git(&["symbolic-ref", "-q", "HEAD"]));
        for name in refs {
            if let Some(path) = git(&["rev-parse", "--git-path", &name]) {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        head
    } else {
        println!("cargo:rerun-if-changed=..");
        let mut sources = Sha256::new();
        fingerprint(Path::new(".."), &mut sources)?;
        format!("src{:x}", sources.finalize())
    };
    println!(
        "cargo:rustc-env=MEEPO_BUILD=dev-{:.16}-{:.16}",
        revision,
        format!("{:x}", wire.finalize())
    );
    Ok(())
}
