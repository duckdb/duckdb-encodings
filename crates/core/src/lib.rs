//! `encodings`: decodes and encodes the character sets of the ICU data repository.
//!
//! Every encoding is a set of scalar functions in the `system.encodings` schema (see [`functions`]), which is
//! where `read_csv(encoding := ...)`, `encode` and `decode` find it. The conversion tables are embedded in one
//! dataset (see [`dataset`]) and unpacked the first time a query uses them.

use duckdb_neo::{Result, error::Error, extension::Extension};

pub mod charmap;
pub mod dataset;
mod list_encodings;
pub mod scalar_functions;

/// Registers the functions of every encoding and `duckdb_encodings()`.
pub fn register(extension: &Extension) -> Result<()> {
    let dataset =
        dataset::Dataset::get().map_err(|error| Error::invalid_input(error.to_string()))?;
    scalar_functions::register(extension, dataset)?;
    list_encodings::register(extension, dataset)
}
