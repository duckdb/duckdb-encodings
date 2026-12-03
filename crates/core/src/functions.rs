//! The scalar functions of an encoding, which DuckDB looks up by name in the `system.encodings` schema:
//!
//! - `"<name>"(data BLOB) -> VARCHAR` decodes the complete input.
//! - `"<name>"(data BLOB, is_last BOOLEAN) -> STRUCT(decoded VARCHAR, consumed BIGINT)` decodes a prefix of a
//!   stream, leaving an incomplete trailing character unconsumed unless `is_last` is set. `read_csv` decodes with it.
//! - `"<name>"(string VARCHAR) -> BLOB` encodes the input.
//!
//! A byte without a mapping is passed through as is, as DuckDB's own decoders do, so a decoded VARCHAR is not
//! necessarily valid UTF-8. The values are therefore read and written as bytes rather than as `str`.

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
    types::BlobValue,
    vector::{DuckDBBytes, RowWriter, Unknown, Vector, VectorWriter},
};

use crate::charmap::CharMap;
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

fn corrupt(error: CorruptDataset) -> Error {
    Error::invalid_input(error.to_string())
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
            .param(FunctionParameter::new::<String>("string"))
            .return_type(types.blob.clone()),
        Encode(encoding),
    )
    .set_schema(SCHEMA)
    .with_bind()
    .with_init()
    .register(extension)
}

/// Decodes into `buffer`, which is resized to fit, and returns the number of bytes consumed and written.
fn decode(
    charmap: &CharMap,
    input: &[u8],
    is_last: bool,
    buffer: &mut Vec<u8>,
) -> Result<(usize, usize)> {
    buffer.resize(charmap.decode_capacity(input.len()), 0);
    let (consumed, written) = charmap.decode_prefix(input, is_last, buffer);
    if u32::try_from(written).is_err() {
        return Err(Error::invalid_input(
            "The decoded string exceeds the maximum string length",
        ));
    }
    Ok((consumed, written))
}

/// Stores bytes in a VARCHAR row without checking them for UTF-8: neo only writes `str` to VARCHAR.
fn set_varchar_bytes(
    writer: &mut VectorWriter<'_, String>,
    row: usize,
    value: &[u8],
) -> Result<()> {
    if row >= writer.len() {
        return Err(Error::invalid_input(format!(
            "row {row} is out of bounds of {} rows",
            writer.len()
        )));
    }
    let slots = writer.as_mut_ptr().cast::<DuckDBBytes<'_>>();
    let bytes = DuckDBBytes::new(writer.arena()?, value)?;
    // SAFETY: the row is in bounds of the flat, writable vector, and the bytes are stored in its arena.
    unsafe {
        slots.add(row).write(bytes);
        writer.set_row_validity(row, true)
    }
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
    init_data.ok_or_else(|| Error::invalid_input("the buffer of the worker is missing"))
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
        let mut output = output.cast::<String>()?;
        output.set_size(vectors.row_count()?)?;
        let input = vectors.get_vector_at::<BlobValue>(0)?;
        let mut writer = output.writer()?;
        let buffer = buffer(init_data)?;
        for (row, blob) in input.reader()?.iter().enumerate() {
            let Some(blob) = blob else {
                writer.set_null(row)?;
                continue;
            };
            let (_, written) = decode(charmap, blob, true, buffer)?;
            set_varchar_bytes(&mut writer, row, &buffer[..written])?;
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
        let rows = vectors.row_count()?;
        let mut output = output.cast::<StreamResult>()?;
        output.set_size(rows)?;
        let input = vectors.get_vector_at::<BlobValue>(0)?.reader()?;
        let is_last = vectors.get_vector_at::<bool>(1)?.reader()?;
        let mut writer = output.row_writer()?;
        let buffer = buffer(init_data)?;
        for row in 0..rows {
            let (Some(blob), Some(&last)) = (input.get(row)?, is_last.get(row)?) else {
                writer.set_null(row)?;
                continue;
            };
            let (consumed, written) = decode(charmap, blob, last, buffer)?;
            set_varchar_bytes(&mut writer.decoded, row, &buffer[..written])?;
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
        let mut output = output.cast::<BlobValue>()?;
        output.set_size(vectors.row_count()?)?;
        let input = vectors.get_vector_at::<String>(0)?.reader()?;
        let strings = input.as_ptr();
        let selection = input.selection();
        let mut writer = output.writer()?;
        let buffer = buffer(init_data)?;
        for row in 0..input.len() {
            if input.is_null(row)? {
                writer.set_null(row)?;
                continue;
            }
            // SAFETY: the row is valid, and the selection maps it to its slot in the reader's storage.
            let string = unsafe { &*strings.add(selection.index(row)) }.get_data();
            buffer.clear();
            charmap.encode(string, buffer).map_err(|offset| {
                Error::invalid_input(format!(
                    "Could not encode the character at byte {offset} in {}",
                    self.0.name
                ))
            })?;
            writer.set(row, buffer)?;
        }
        Ok(())
    }
}
