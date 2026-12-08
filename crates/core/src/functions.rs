//! The scalar functions of an encoding, which DuckDB looks up by name in the `system.encodings` schema:
//!
//! - `"<name>"(data BLOB) -> VARCHAR` decodes the complete input.
//! - `"<name>"(data BLOB, is_last BOOLEAN) -> STRUCT(decoded VARCHAR, consumed BIGINT)` decodes a prefix of a
//!   stream, leaving an incomplete trailing character unconsumed unless `is_last` is set. `read_csv` decodes with it.
//! - `"<name>"(string VARCHAR) -> BLOB` encodes the input.
//!
//! Decoding fails on a byte that is not ASCII and has no mapping, while ASCII without a mapping is passed through as
//! is, so the decoded VARCHAR is always valid UTF-8. Encoding reads its input as bytes, so that a VARCHAR that is not
//! valid UTF-8 fails to encode rather than panicking.

use duckdb_neo::{
    AsDuckDB, DuckDBType, Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::VectorCollection,
    error::Error,
    extension::Extension,
    logical_type::LogicalType,
    scalar::{ScalarBindCallbacks, ScalarCallbacks, ScalarFunctionBuilder, ScalarInitCallbacks},
    signature::{FunctionParameter, SignatureBuilder},
    types::{BlobValue, Varchar},
    vector::{CombinedVectorIterator, RowWriter, Unknown, Vector},
};

use crate::charmap::{CharMap, UnmappedByte};
use crate::dataset::{CorruptDataset, Dataset, EncodingTable};

/// The schema of the system catalog that holds the functions of the encodings.
pub const SCHEMA: &str = "encodings";

/// What every function of an encoding name works with: its table, and the name for error messages.
#[derive(Clone, Copy)]
struct Encoding {
    table: &'static EncodingTable,
    name: &'static str,
}

impl Encoding {
    fn charmap(&self) -> Result<&'static CharMap> {
        self.table.charmap().map_err(corrupt)
    }
}

#[cold]
fn corrupt(error: CorruptDataset) -> Error {
    Error::invalid_input(error.to_string())
}

#[cold]
fn unmapped_byte(encoding: Encoding, unmapped: UnmappedByte) -> Error {
    Error::invalid_input(format!(
        "Could not decode the byte 0x{:02X} at byte {} in {}",
        unmapped.byte, unmapped.offset, encoding.name
    ))
}

#[cold]
fn unencodable(encoding: Encoding, offset: usize) -> Error {
    Error::invalid_input(format!(
        "Could not encode the character at byte {offset} in {}",
        encoding.name
    ))
}

#[cold]
fn string_too_long() -> Error {
    Error::invalid_input("The decoded string exceeds the maximum string length")
}

#[cold]
fn missing_buffer() -> Error {
    Error::invalid_input("the buffer of the worker is missing")
}

/// The result of the streaming overload.
#[derive(AsDuckDB)]
#[duckdb(writer)]
struct StreamResult {
    decoded: String,
    consumed: i64,
}

/// The types of the signatures, created once for all functions.
struct Types {
    varchar: LogicalType,
    blob: LogicalType,
    stream_result: LogicalType,
}

/// Registers the functions of every name in the dataset.
pub fn register(extension: &Extension, dataset: &'static Dataset) -> Result<()> {
    let types = Types {
        varchar: String::logical_type(extension)?,
        blob: BlobValue::logical_type(extension)?,
        stream_result: StreamResult::logical_type(extension)?,
    };
    for name in &dataset.names {
        let encoding = Encoding {
            table: &dataset.tables[name.table],
            name: &name.name,
        };
        register_name(extension, &types, &function_name(&name.name), encoding)?;
    }
    Ok(())
}

/// The functions of an encoding are named after it, in lowercase.
pub fn function_name(encoding_name: &str) -> String {
    encoding_name.to_ascii_lowercase()
}

fn register_name(
    extension: &Extension,
    types: &Types,
    function_name: &str,
    encoding: Encoding,
) -> Result<()> {
    ScalarFunctionBuilder::new(
        function_name,
        SignatureBuilder::new()
            .param(FunctionParameter::new::<BlobValue>("data"))
            .return_type(types.varchar.clone()),
        DecodeAll(encoding),
    )
    .set_schema(SCHEMA)
    .with_bind()
    .with_init()
    .register(extension)?;

    ScalarFunctionBuilder::new(
        function_name,
        SignatureBuilder::new()
            .param(FunctionParameter::new::<BlobValue>("data"))
            .param(FunctionParameter::new::<bool>("is_last"))
            .return_type(types.stream_result.clone()),
        DecodeStream(encoding),
    )
    .set_schema(SCHEMA)
    .with_bind()
    .with_init()
    .register(extension)?;

    ScalarFunctionBuilder::new(
        function_name,
        SignatureBuilder::new()
            .param(FunctionParameter::new::<Varchar>("string"))
            .return_type(types.blob.clone()),
        Encode(encoding),
    )
    .set_schema(SCHEMA)
    .with_bind()
    .with_init()
    .register(extension)
}

/// Decodes into `buffer`, which is resized to fit, and returns the number of bytes consumed and the decoded text.
fn decode<'b>(
    encoding: Encoding,
    charmap: &CharMap,
    input: &[u8],
    is_last: bool,
    buffer: &'b mut Vec<u8>,
) -> Result<(usize, &'b str)> {
    buffer.resize(charmap.decode_capacity(input.len()), 0);
    let (consumed, decoded) = charmap
        .decode_prefix(input, is_last, buffer)
        .map_err(|unmapped| unmapped_byte(encoding, unmapped))?;
    if u32::try_from(decoded.len()).is_err() {
        return Err(string_too_long());
    }
    Ok((consumed, decoded))
}

/// Every worker keeps the buffer it decodes or encodes into.
macro_rules! init_buffer {
    ($function:ident) => {
        impl ScalarInitCallbacks for $function {
            fn init(&self, _context: &Context, _bind_data: Option<&()>) -> Result<Vec<u8>> {
                Ok(Vec::new())
            }
        }
    };
}

fn buffer(init_data: Option<&mut Vec<u8>>) -> Result<&mut Vec<u8>> {
    init_data.ok_or_else(missing_buffer)
}

struct DecodeAll(Encoding);
struct DecodeStream(Encoding);
struct Encode(Encoding);

// The tables are unpacked when a query is bound, rather than while it runs
impl ScalarBindCallbacks for DecodeAll {
    fn bind(&self, _context: &Context, _arguments: BindArguments<'_>) -> Result<()> {
        self.0.charmap().map(|_| ())
    }
}

impl ScalarBindCallbacks for DecodeStream {
    fn bind(&self, _context: &Context, _arguments: BindArguments<'_>) -> Result<()> {
        self.0.charmap().map(|_| ())
    }
}

impl ScalarBindCallbacks for Encode {
    fn bind(&self, _context: &Context, _arguments: BindArguments<'_>) -> Result<()> {
        self.0.charmap()?.prepare_encode();
        Ok(())
    }
}

init_buffer!(DecodeAll);
init_buffer!(DecodeStream);
init_buffer!(Encode);

impl ScalarCallbacks for DecodeAll {
    type BindData = ();
    type InitData = Vec<u8>;

    fn exec(
        &self,
        _context: &Context,
        _bind_data: Option<&()>,
        init_data: Option<&mut Vec<u8>>,
        vectors: &mut VectorCollection,
        output: Vector<'_, Unknown>,
    ) -> Result<()> {
        let charmap = self.0.charmap()?;
        let buffer = buffer(init_data)?;

        let rows = vectors.row_count()?;
        let input = vectors.get_vector_at::<BlobValue>(0)?.reader()?;

        let mut output = output.cast::<String>()?;
        output.set_size(rows)?;
        let mut writer = output.writer()?;

        for (row, blob) in input.iter().enumerate() {
            let Some(blob) = blob else {
                writer.set_null(row)?;
                continue;
            };
            let (_, decoded) = decode(self.0, charmap, blob, true, buffer)?;
            writer.set(row, decoded)?;
        }
        Ok(())
    }
}

impl ScalarCallbacks for DecodeStream {
    type BindData = ();
    type InitData = Vec<u8>;

    fn exec(
        &self,
        _context: &Context,
        _bind_data: Option<&()>,
        init_data: Option<&mut Vec<u8>>,
        vectors: &mut VectorCollection,
        output: Vector<'_, Unknown>,
    ) -> Result<()> {
        let charmap = self.0.charmap()?;
        let buffer = buffer(init_data)?;

        let rows = vectors.row_count()?;
        let input = CombinedVectorIterator::new((
            vectors.get_vector_at::<BlobValue>(0)?.reader()?,
            vectors.get_vector_at::<bool>(1)?.reader()?,
        ))?;

        let mut output = output.cast::<StreamResult>()?;
        output.set_size(rows)?;
        let mut writer = output.row_writer()?;

        for (row, (blob, is_last)) in input.enumerate() {
            let (Some(blob), Some(&is_last)) = (blob, is_last) else {
                writer.set_null(row)?;
                continue;
            };
            let (consumed, decoded) = decode(self.0, charmap, blob, is_last, buffer)?;
            writer.decoded.set(row, decoded)?;
            writer.consumed.set(row, &(consumed as i64))?;
            writer.set_valid(row)?;
        }
        Ok(())
    }
}

impl ScalarCallbacks for Encode {
    type BindData = ();
    type InitData = Vec<u8>;

    fn exec(
        &self,
        _context: &Context,
        _bind_data: Option<&()>,
        init_data: Option<&mut Vec<u8>>,
        vectors: &mut VectorCollection,
        output: Vector<'_, Unknown>,
    ) -> Result<()> {
        let charmap = self.0.charmap()?;
        let buffer = buffer(init_data)?;

        let rows = vectors.row_count()?;
        let input = vectors.get_vector_at::<Varchar>(0)?.reader()?;

        let mut output = output.cast::<BlobValue>()?;
        output.set_size(rows)?;
        let mut writer = output.writer()?;

        for (row, string) in input.iter().enumerate() {
            let Some(string) = string else {
                writer.set_null(row)?;
                continue;
            };
            buffer.clear();
            charmap
                .encode(string, buffer)
                .map_err(|offset| unencodable(self.0, offset))?;
            writer.set(row, buffer)?;
        }
        Ok(())
    }
}
