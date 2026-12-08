//! top — multicall CLI over system backend(s).
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

const MAP: &[(&str, &[&str])] = &[("*", &["top"])];

fn usage() -> ! {
    eprintln!("usage: top <command> [args]\ncommands: ");
    std::process::exit(2);
}

fn main() -> ExitCode {
    let argv0 = env::args().next().unwrap_or_default();
    let base = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    let mut sub: Option<String> = None;
    if MAP.iter().any(|(c, _)| *c == base) {
        // argv0 names a mapped command (e.g. symlinked as 'ps')
        sub = Some(base);
    } else if !args.is_empty() {
        let first = args[0].to_string_lossy().to_string();
        if MAP.iter().any(|(c, _)| *c == first) {
            sub = Some(first);
            args.remove(0);
        }
    }
    let sub = match sub {
        Some(s) => s,
        None => {
            // no mapped subcommand — fall through to wildcard backend
            // with all args intact
            let backends: &[&str] = MAP
                .iter()
                .find(|(c, _)| *c == "*")
                .map(|(_, b)| *b)
                .unwrap_or(&[]);
            for b in backends {
                match top::run_backend(b, &args) {
                    Ok(Some(st)) => return ExitCode::from(if st.success() { 0 } else { 1 }),
                    Ok(None) => continue,
                    Err(e) => {
                        eprintln!("top: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            eprintln!("top: no backend found (tried: {})", backends.join(", "));
            return ExitCode::FAILURE;
        }
    };
    let backends: &[&str] = MAP
        .iter()
        .find(|(c, _)| *c == sub)
        .or_else(|| MAP.iter().find(|(c, _)| *c == "*"))
        .map(|(_, b)| *b)
        .unwrap_or(&[]);
    if backends.is_empty() {
        usage();
    }
    for b in backends {
        match top::run_backend(b, &args) {
            Ok(Some(st)) => return ExitCode::from(if st.success() { 0 } else { 1 }),
            Ok(None) => continue,
            Err(e) => {
                eprintln!("top: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!(
        "top: no backend found for '{sub}' (tried: {})",
        backends.join(", ")
    );
    ExitCode::FAILURE
}
