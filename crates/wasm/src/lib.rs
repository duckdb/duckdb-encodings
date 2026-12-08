use duckdb_neo::{Result, duckdb_entrypoint_c_api_v2, extension::Extension};

#[duckdb_entrypoint_c_api_v2(extension_name = "encodings", api_version = "v2.1.0")]
pub fn entrypoint(extension: &Extension) -> Result<()> {
    encodings_core::register(extension)
}
