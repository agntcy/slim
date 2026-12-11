// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

// The schema generator depends on the native-only `ServerConfig` and filesystem
// access; it is meaningless in a browser, so on wasm32 it compiles to a no-op.
cfg_if::cfg_if! {
    if #[cfg(not(target_arch = "wasm32"))] {
        use schemars::{schema_for, JsonSchema};
        use slim_config::client::ClientConfig;
        use slim_config::server::ServerConfig;
        use std::fs::File;
        use std::io::Write;
        use std::path::PathBuf;

        /// Whether the value is a UUID, which is what a `serde(default)` function
        /// such as `default_link_id` produces.
        fn is_uuid(value: &str) -> bool {
            let bytes = value.as_bytes();
            if bytes.len() != 36 {
                return false;
            }
            bytes.iter().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => *b == b'-',
                _ => b.is_ascii_hexdigit(),
            })
        }

        /// Drop `"default"` entries whose value is a random UUID.
        ///
        /// Schemars calls `serde(default)` functions while it builds the schema, so a
        /// default that generates a new id on every call makes two runs of this
        /// generator produce different files. Removing that value leaves the schema
        /// otherwise unchanged and makes the output byte for byte reproducible.
        fn drop_uuid_defaults(schema_json: &str) -> String {
            let mut kept: Vec<&str> = Vec::new();
            for line in schema_json.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("\"default\": \"") {
                    let value = rest.trim_end_matches(',').trim_end_matches('"');
                    if is_uuid(value) {
                        continue;
                    }
                }
                kept.push(line);
            }
            kept.join("\n")
        }

        fn write_schema<T: JsonSchema>(file_name: &str) {
            let schema = schema_for!(T);
            let raw = serde_json::to_string_pretty(&schema).unwrap();
            let schema_json = drop_uuid_defaults(&raw);

            let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            path.push(format!("src/schema/{}", file_name));

            let mut file = File::create(&path).unwrap();
            file.write_all(schema_json.as_bytes()).unwrap();
            println!("Schema written to {:?}", path);
        }

        fn main() {
            write_schema::<ClientConfig>("client-config.schema.json");
            write_schema::<ServerConfig>("server-config.schema.json");
        }
    } else {
        fn main() {}
    }
}
