//! Native Windows formats. Loading ETL containers requires OpenTraceW.
//! Interpreting the records and PE CodeView data is independent of Windows.
mod pe;
pub use pe::loaded_pe;

#[cfg(windows)]
mod etl;
#[cfg(any(windows, test))]
mod events;
#[cfg(any(windows, test))]
mod io;
#[cfg(any(windows, test))]
mod pmc;
#[cfg(any(windows, test))]
mod symbols;
#[cfg(any(windows, test))]
mod trace;
#[cfg(windows)]
pub use etl::etl;

#[cfg(test)]
mod tests;
