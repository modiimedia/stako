use crate::spec::ManifestSpec;

pub fn json_schema() -> serde_json::Value {
    schemars::schema_for!(ManifestSpec).to_value()
}
