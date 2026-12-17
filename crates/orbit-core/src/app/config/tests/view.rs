use serde_json::json;

use crate::app::config::view::{ConfigKeysProfile, key_catalog};

#[test]
fn key_catalog_cli_and_http_profiles_share_underlying_key_list() {
    let catalog = key_catalog();
    let entries = catalog.entries();
    assert!(!entries.is_empty());

    let cli = catalog.json(ConfigKeysProfile::Cli);
    let http = catalog.json(ConfigKeysProfile::Http);

    assert_eq!(
        cli.as_object()
            .expect("cli catalog object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["keys"]
    );
    assert_eq!(
        http.as_object()
            .expect("http catalog object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["keys", "sections", "crew_fields"]
    );

    let cli_keys = cli["keys"].as_array().expect("cli keys array");
    let http_keys = http["keys"].as_array().expect("http keys array");
    assert_eq!(cli_keys.len(), entries.len());
    assert_eq!(http_keys.len(), entries.len());

    for (entry, (cli_entry, http_entry)) in
        entries.iter().zip(cli_keys.iter().zip(http_keys.iter()))
    {
        assert_eq!(cli_entry["key"], entry.key);
        assert_eq!(http_entry["key"], entry.key);

        assert_eq!(cli_entry["type"], entry.value_type);
        assert!(cli_entry.get("value_type").is_none());
        assert!(cli_entry.get("options").is_none());
        assert!(cli_entry.get("section_title").is_none());
        assert!(cli_entry.get("settable").is_none());

        assert_eq!(http_entry["value_type"], entry.value_type);
        assert!(http_entry.get("type").is_none());
        assert_eq!(http_entry["options"], json!(entry.options));
        assert_eq!(http_entry["section_title"], entry.section_title);
        assert_eq!(http_entry["settable"], entry.settable);

        for shared in ["section", "description", "detail", "allowed"] {
            assert_eq!(
                cli_entry[shared], http_entry[shared],
                "shared field {shared} diverged for {}",
                entry.key
            );
        }
    }
}
