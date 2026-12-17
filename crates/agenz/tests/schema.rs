//! The agent file schema ships inside this crate (so the crate and the Python sdist build
//! on their own); `schema/` at the repository root keeps a copy for editors and the
//! website. They must not drift.

#[test]
fn the_root_schema_copy_matches_the_crate() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/agenz-v1.schema.json");
    let copy = std::fs::read_to_string(&root).expect("schema/agenz-v1.schema.json at the repository root");
    assert!(
        copy == agenz::FILE_SCHEMA,
        "schema/agenz-v1.schema.json differs from crates/agenz/schema/agenz-v1.schema.json; \
         edit the crate's copy and run: cp crates/agenz/schema/agenz-v1.schema.json schema/"
    );
    let parsed: serde_json::Value = serde_json::from_str(agenz::FILE_SCHEMA).unwrap();
    assert_eq!(parsed["$schema"], "https://json-schema.org/draft/2020-12/schema");
}
