//! Tariffs, price curves, cost accounting, invoices and price providers.
//!
//! A [`Tariff`] describes the contract: how the energy price is formed (fixed, time of use,
//! market-linked or supplier-published), grid fees (time-variable where offered), levies,
//! VAT, fixed fees and export remuneration. With market or supplier prices it produces the
//! import and export [`PriceCurve`]s the planner optimises against, and [`costs`] turns
//! measured energy flows into money.

pub mod capacity;
pub mod costs;
pub mod curve;
pub mod invoice;
pub mod providers;
pub mod series;
pub mod tariff;
pub mod tempo;

pub use capacity::{Capacity, CapacityCharge, Measure, PeakCost, Step, When};
pub use costs::{CostSummary, Flow, Projection, Savings, project, savings, summarize};
pub use curve::{Components, PriceCurve, PricePoint};
pub use invoice::{Invoice, InvoiceKind, InvoiceStatus, Reconciliation, reconcile};
pub use providers::{PriceKind, PriceProvider, ProviderConfig};
pub use tariff::{EnergyPrice, ExportPrice, ExportTariff, Fee, Period, Schedule, Settlement, Tariff, Window};
pub use tempo::{DayColour, EjpPrices, TempoPrices};
