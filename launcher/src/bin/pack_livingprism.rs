//! Clean standalone packer creating a zero-overhead `LPBN01` single-file `LivingPrism.exe`.
//!
//! Usage:
//!   pack_livingprism --stub <LivingPrism.exe> --zip <bundle.zip> --out <LivingPrism_packed.exe>

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use living_prism::bundle::append_bundle_to_stub;
use living_prism::config::atomic_write_bytes;

struct PackArgs {
    stub: PathBuf,
    zip: PathBuf,
    out: PathBuf,
}

fn parse_args() -> Result<PackArgs, String> {
    let mut stub: Option<PathBuf> = None;
    let mut zip: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;

    let mut it = std::env::args_os().skip(1);
    while let Some(arg) = it.next() {
        match arg.to_string_lossy().as_ref() {
            "--stub" => {
                let v = it.next().ok_or("--stub requires a path")?;
                stub = Some(PathBuf::from(v));
            }
            "--zip" => {
                let v = it.next().ok_or("--zip requires a path")?;
                zip = Some(PathBuf::from(v));
            }
            "--out" => {
                let v = it.next().ok_or("--out requires a path")?;
                out = Some(PathBuf::from(v));
            }
            "-h" | "--help" => {
                return Err(
                    "Usage: pack_livingprism --stub <LivingPrism.exe> --zip <bundle.zip> --out <OUT.exe>"
                        .to_string(),
                );
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
    }

    Ok(PackArgs {
        stub: stub.ok_or("Missing required --stub <LivingPrism.exe>")?,
        zip: zip.ok_or("Missing required --zip <bundle.zip>")?,
        out: out.ok_or("Missing required --out <LivingPrism_packed.exe>")?,
    })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    let stub_bytes = match fs::read(&args.stub) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed reading stub {}: {e}", args.stub.display());
            return ExitCode::FAILURE;
        }
    };
    let zip_bytes = match fs::read(&args.zip) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed reading bundle ZIP {}: {e}", args.zip.display());
            return ExitCode::FAILURE;
        }
    };

    let (packed, trailer) = match append_bundle_to_stub(&stub_bytes, &zip_bytes) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("Pack validation failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(e) = atomic_write_bytes(&args.out, &packed) {
        eprintln!("Failed writing packed exe {}: {e}", args.out.display());
        return ExitCode::FAILURE;
    }

    println!("Packed LivingPrism single-file executable successfully:");
    println!("  Output:      {}", args.out.display());
    println!("  Stub bytes:  {}", trailer.payload_offset);
    println!("  ZIP bytes:   {}", trailer.payload_len);
    println!("  Total bytes: {}", packed.len());
    println!("  Entries:     {}", trailer.entry_count);
    println!("  ZIP SHA-256: {}", trailer.sha256_hex());
    ExitCode::SUCCESS
}
