//! Weather-market metadata: the resolving airport and its true local
//! end-of-day, which Polymarket's noon-UTC `endDate` placeholder gets wrong.

pub mod airports;
pub mod location;

pub use airports::lookup as lookup_airport;
pub use location::weather_end_date_override;
