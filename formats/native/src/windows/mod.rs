//! Native Windows formats. Loading ETL containers requires OpenTraceW.
//! Interpreting the records and PE CodeView data is independent of Windows.
mod pe;
pub use pe::loaded_pe;
