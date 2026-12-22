fn main() {
    // Derleme zamanı damgası: Hakkında ekranında ve güncelleme denetleyicisinde kullanılır.
    let now = chrono::Utc::now();
    let date = now.format("%Y-%m-%d %H:%M UTC").to_string();
    let timestamp = now.timestamp();
    let iso = now.to_rfc3339();
    println!("cargo:rustc-env=VEILANON_BUILD_DATE={date}");
    println!("cargo:rustc-env=VEILANON_BUILD_TIMESTAMP={timestamp}");
    println!("cargo:rustc-env=VEILANON_BUILD_ISO={iso}");

    let git_commit = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "release".into());
    println!("cargo:rustc-env=VEILANON_GIT_COMMIT={git_commit}");

    let rustc = std::process::Command::new(option_env!("RUSTC").unwrap_or("rustc"))
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_else(|| "stable".into());
    println!("cargo:rustc-env=RUSTC_VERSION={}", rustc.trim());

    println!("cargo:rerun-if-changed=.env");
    println!("cargo:rerun-if-changed=../.env");
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidates = [manifest_dir.join(".env"), manifest_dir.join("..").join(".env")];
    for path in &candidates {
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(contents) => {
                    let embedded_count = embed_env_file(&contents);
                    let secret_skipped = contents.lines().filter(|l| {
                        let k = l.split_once('=').map(|(k,_)| k.trim()).unwrap_or("");
                        SECRET_KEYS.contains(&k)
                    }).count();
                    if secret_skipped > 0 {
                        println!("cargo:warning=veilanon: {} secret keys SKIPPED (never embedded) from {}", secret_skipped, path.display());
                    }
                    println!(
                        "cargo:warning=veilanon: {} public environment variables embedded from {}",
                        embedded_count,
                        path.display()
                    );
                }
                Err(e) => println!("cargo:warning=veilanon: {} okunamadı: {e}", path.display()),
            };
            break;
        }
    }
    // Fallback: process environment variables.
    let mut process_env_count = 0usize;
    for &key in EMBEDDABLE_KEYS {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                emit_obfuscated_env(key, &val);
                process_env_count += 1;
            }
        }
    }
    if process_env_count > 0 {
        println!(
            "cargo:warning=veilanon: {} environment variables embedded from process env",
            process_env_count
        );
    }

    tauri_build::build();

    embed_test_comctl32_manifest();
}

/// Windows/GNU test harnesses link against the system `comctl32.dll` v5, which
/// does not export `TaskDialogIndirect` (imported by the Tauri/windows stack).
/// The app binary gets a v6 manifest from the Tauri build; unit-test binaries do
/// not, and die at load time with STATUS_ENTRYPOINT_NOT_FOUND. Embed a minimal
/// v6 activation-context manifest into test targets only.
#[cfg(windows)]
fn embed_test_comctl32_manifest() {
    use std::process::Command;

    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    // MSVC builds receive their manifest from tauri-build; only the GNU
    // toolchain test binaries need this explicit comctl32 v6 context.
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("windows-gnu") {
        return;
    }
    let out_dir = std::path::PathBuf::from(out_dir);
    let manifest_path = out_dir.join("test-comctl32.manifest");
    let rc_path = out_dir.join("test-comctl32.rc");
    let obj_path = out_dir.join("test-comctl32.res.o");

    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*" />
    </dependentAssembly>
  </dependency>
</assembly>
"#;

    // Best-effort: builds without windres (MSVC toolchain) simply skip this.
    if Command::new("windres").arg("--version").output().is_err() {
        return;
    }
    if std::fs::write(&manifest_path, manifest).is_err() {
        return;
    }
    let rc = format!(
        "1 24 \"{}\"\n",
        manifest_path.display().to_string().replace('\\', "/")
    );
    if std::fs::write(&rc_path, rc).is_err() {
        return;
    }
    let compiled = Command::new("windres")
        .arg(&rc_path)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&obj_path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if compiled {
        println!("cargo:rustc-link-arg={}", obj_path.display());
    }
}

#[cfg(not(windows))]
fn embed_test_comctl32_manifest() {}

const EMBEDDABLE_KEYS: &[&str] = &[
    "VEILANON_SUPABASE_URL",
    "VEILANON_SUPABASE_ANON_KEY",
    "VEILANON_LIVEKIT_URL",
    "VEILANON_R2_ACCOUNT_ID",
    "VEILANON_R2_BUCKET",
    "VEILANON_UPSTASH_REDIS_REST_URL",
    "VEILANON_QDRANT_URL",
    "VEILANON_TENOR_API_KEY",
    "VEILANON_GIPHY_API_KEY",
];
const SECRET_KEYS: &[&str] = &[
    "VEILANON_SUPABASE_SERVICE_ROLE_KEY",
    "VEILANON_SUPABASE_DB_URL",
    "VEILANON_R2_ACCESS_KEY_ID",
    "VEILANON_R2_SECRET_ACCESS_KEY",
    "VEILANON_SENTRY_DSN",
    "VEILANON_UPSTASH_REDIS_REST_TOKEN",
    "VEILANON_QDRANT_API_KEY",
];

const OBF_KEY: &[u8] = b"vEiLaNoN_sEcUrE_sTrInG_mAsK_2026_xOr";

/// Masks a string using rolling XOR and returns a lowercase hex string.
/// This prevents plaintext URLs/keys from appearing in the compiled `.rodata`
/// and blocks simple extraction via `strings` or basic binary analysis.
fn mask_string(val: &str) -> String {
    let masked: Vec<u8> = val
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(i, &b)| b ^ OBF_KEY[i % OBF_KEY.len()])
        .collect();
    masked.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Emits `cargo:rustc-env=KEY_OBF=HEX_STRING`.
fn emit_obfuscated_env(key: &str, value: &str) {
    let masked_hex = mask_string(value);
    println!("cargo:rustc-env={key}_OBF={masked_hex}");
}

fn canonical_embed_key(raw_key: &str) -> Option<&'static str> {
    let upper = raw_key.trim().to_ascii_uppercase();
    match upper.as_str() {
        "VEILANON_SUPABASE_URL" | "SUPABASE_URL" | "NEXT_PUBLIC_SUPABASE_URL" | "PUBLIC_SUPABASE_URL" | "VITE_SUPABASE_URL" => Some("VEILANON_SUPABASE_URL"),
        "VEILANON_SUPABASE_ANON_KEY" | "SUPABASE_ANON_KEY" | "SUPABASE_KEY" | "NEXT_PUBLIC_SUPABASE_ANON_KEY" | "PUBLIC_SUPABASE_ANON_KEY" | "VITE_SUPABASE_ANON_KEY" => Some("VEILANON_SUPABASE_ANON_KEY"),
        "VEILANON_LIVEKIT_URL" | "LIVEKIT_URL" | "PUBLIC_LIVEKIT_URL" | "NEXT_PUBLIC_LIVEKIT_URL" | "TAURI_LIVEKIT_URL" | "VITE_LIVEKIT_URL" => Some("VEILANON_LIVEKIT_URL"),
        "VEILANON_R2_ACCOUNT_ID" | "R2_ACCOUNT_ID" | "CLOUDFLARE_ACCOUNT_ID" | "ACCOUNT_ID" => Some("VEILANON_R2_ACCOUNT_ID"),
        "VEILANON_R2_BUCKET" | "R2_BUCKET" | "R2_BUCKET_NAME" | "BUCKET_NAME" => Some("VEILANON_R2_BUCKET"),
        "VEILANON_UPSTASH_REDIS_REST_URL" | "UPSTASH_REDIS_REST_URL" | "REDIS_URL" => Some("VEILANON_UPSTASH_REDIS_REST_URL"),
        "VEILANON_QDRANT_URL" | "QDRANT_URL" => Some("VEILANON_QDRANT_URL"),
        "VEILANON_TENOR_API_KEY" | "TENOR_API_KEY" => Some("VEILANON_TENOR_API_KEY"),
        "VEILANON_GIPHY_API_KEY" | "GIPHY_API_KEY" => Some("VEILANON_GIPHY_API_KEY"),
        _ => None,
    }
}

/// Emits obfuscated cargo env ONLY for whitelisted NON-SECRET keys.
fn embed_env_file(contents: &str) -> usize {
    let mut count = 0usize;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some(kv) => kv,
            None => continue,
        };
        let canonical_key = match canonical_embed_key(key) {
            Some(k) => k,
            None => continue,
        };
        let mut value = value.trim().to_string();
        if !value.starts_with('"') && !value.starts_with('\'') {
            if let Some((val_part, _)) = value.split_once(" #") {
                value = val_part.trim().to_string();
            }
        }
        if value.len() >= 2 {
            let first = value.chars().next().unwrap();
            let last = value.chars().last().unwrap();
            if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
                value = value[1..value.len() - 1].to_string();
            }
        }
        if value.contains('\n') || value.contains('\r') || value.is_empty() {
            continue;
        }
        emit_obfuscated_env(canonical_key, &value);
        count += 1;
    }
    count
}
