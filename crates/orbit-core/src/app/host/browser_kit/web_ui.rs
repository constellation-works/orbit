//! Whether a repository has a web UI that workers would check in a browser,
//! so onboarding knows when to offer the kit.

use std::io::Read;
use std::path::Path;

/// Directories that hold dependencies, build output or Orbit state rather
/// than the repository's own pages.
const SKIPPED_DIRS: [&str; 5] = ["node_modules", "target", "vendor", "dist", "build"];

const MAX_DEPTH: usize = 4;

/// Entries examined before giving up, so a huge tree stays cheap.
const MAX_ENTRIES: usize = 20_000;

/// Cap on `package.json` reads so a malformed or generated file stays cheap.
const MAX_PACKAGE_JSON_BYTES: u64 = 1024 * 1024;

/// Exact npm package names in `dependencies` or `devDependencies` that mark a
/// root `package.json` as a web UI rather than a plain Node CLI or library.
const WEB_UI_PACKAGES: &[&str] = &[
    "alpinejs",
    "astro",
    "ember-source",
    "gatsby",
    "htmx.org",
    "lit",
    "next",
    "nuxt",
    "parcel",
    "preact",
    "react",
    "react-dom",
    "react-router-dom",
    "react-scripts",
    "solid-js",
    "storybook",
    "svelte",
    "tailwindcss",
    "vite",
    "vue",
    "webpack-dev-server",
];

/// Scoped npm package prefixes in `dependencies` or `devDependencies` that
/// mark a root `package.json` as a web UI.
const WEB_UI_PACKAGE_PREFIXES: &[&str] = &[
    "@angular/",
    "@astrojs/",
    "@builder.io/qwik",
    "@nuxt/",
    "@remix-run/",
    "@solidjs/",
    "@storybook/",
    "@sveltejs/",
    "@tauri-apps/",
    "@vitejs/",
    "@vue/",
];

/// What marks the repository at `root` as having a web UI: a root
/// `package.json` declaring a frontend framework or UI dependency, or the
/// first HTML file a shallow walk finds (relative path). `None` when neither
/// exists.
pub fn web_ui_marker(root: &Path) -> Option<String> {
    let package_json = root.join("package.json");
    if package_json.is_file() && package_json_has_web_ui(&package_json) {
        return Some("package.json".to_string());
    }
    let mut budget = MAX_ENTRIES;
    find_html(root, root, MAX_DEPTH, &mut budget)
}

fn package_json_has_web_ui(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_PACKAGE_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_PACKAGE_JSON_BYTES
    {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    ["dependencies", "devDependencies"]
        .into_iter()
        .any(|field| {
            object
                .get(field)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|deps| deps.keys().any(|name| is_web_ui_package(name)))
        })
}

fn is_web_ui_package(name: &str) -> bool {
    WEB_UI_PACKAGES.contains(&name)
        || WEB_UI_PACKAGE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

fn find_html(root: &Path, dir: &Path, depth: usize, budget: &mut usize) -> Option<String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    let mut subdirs = Vec::new();
    for entry in entries {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref()) {
                subdirs.push(entry.path());
            }
        } else if kind.is_file() && (name.ends_with(".html") || name.ends_with(".htm")) {
            let path = entry.path();
            return Some(
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
            );
        }
    }
    if depth == 0 {
        return None;
    }
    subdirs
        .iter()
        .find_map(|subdir| find_html(root, subdir, depth - 1, budget))
}
