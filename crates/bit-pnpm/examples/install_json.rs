//! Run pnpm 12's engine on an install-options JSON (the shape `@pnpm/napi`'s `install` takes):
//! `cargo run -p bit-pnpm --example install_json -- options.json [--dir <path to use instead of the JSON's dir>]`
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let text = std::fs::read_to_string(&args[0]).expect("reading the options");
    let text = match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("--dir"), Some(to)) => {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            let from = v["dir"].as_str().unwrap().to_string();
            text.replace(&from, to)
        }
        _ => text,
    };
    let mut options: bit_pnpm::InstallOptions =
        serde_json::from_str(&text).expect("install options");
    options.reporter = None;
    let t = std::time::Instant::now();
    match bit_pnpm::install(options) {
        Ok(store) => println!(
            "installed in {:.1}s (store {store})",
            t.elapsed().as_secs_f64()
        ),
        Err(e) => {
            eprintln!("install failed: {e}");
            std::process::exit(1);
        }
    }
}
