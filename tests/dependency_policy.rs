//! AC-005-1: every direct dependency is approved, and none is an AI vendor SDK.

use std::collections::BTreeSet;
use std::process::Command;

const ALLOWED: [&str; 16] = [
    "axum",
    "clap",
    "redis",
    "reqwest",
    "rmcp",
    "serde",
    "serde_json",
    "sqlx",
    "subtle",
    "time",
    "tokio",
    "tracing",
    "tracing-subscriber",
    "utoipa",
    "utoipa-swagger-ui",
    "uuid",
];

const VENDOR_NAMES: [&str; 8] = [
    "anthropic",
    "claude",
    "gemini",
    "genai",
    "llm",
    "muse",
    "ollama",
    "openai",
];

#[test]
fn direct_dependencies_match_the_allowlist() {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata runs");
    assert!(output.status.success(), "{output:?}");
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON");

    // Includes development and build dependencies.
    let declared: BTreeSet<&str> = metadata["packages"][0]["dependencies"]
        .as_array()
        .expect("dependencies are listed")
        .iter()
        .map(|dependency| dependency["name"].as_str().expect("names are strings"))
        .collect();

    assert_eq!(declared, BTreeSet::from(ALLOWED));
}

#[test]
fn allowlist_has_no_ai_vendor_sdk() {
    for name in ALLOWED {
        for vendor in VENDOR_NAMES {
            assert!(!name.contains(vendor), "{name} looks like a vendor SDK");
        }
    }
}
