//! Invoices from suppliers and their reconciliation with our own accounting.

use openhems_units::{Energy, Interval, Money};
use serde::{Deserialize, Serialize};

use crate::costs::CostSummary;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceStatus {
    Draft,
    Open,
    Paid,
    Void,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceKind {
    /// Billing of actual consumption.
    Usage,
    /// Advance payment.
    Advance,
    /// Final or annual settlement.
    Settlement,
    Credit,
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Invoice {
    pub id: String,
    #[serde(default)]
    pub number: Option<String>,
    pub period: Interval,
    pub kind: InvoiceKind,
    pub status: InvoiceStatus,
    /// Billed energy, if stated.
    #[serde(default)]
    pub energy: Option<Energy>,
    /// Gross total.
    pub total: Money,
    #[serde(default)]
    pub currency: Option<String>,
    /// Where the document can be fetched, if anywhere.
    #[serde(default)]
    pub document: Option<String>,
}

/// Our computation for an invoice period next to the invoice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reconciliation {
    pub invoice: Invoice,
    pub computed: CostSummary,
    /// invoice − computed
    pub difference: Money,
    pub energy_difference: Option<Energy>,
    /// Within tolerance.
    pub matches: bool,
}

/// Compares an invoice with our own accounting. `tolerance` is relative (0.02 = 2 %).
pub fn reconcile(invoice: &Invoice, computed: CostSummary, tolerance: f64) -> Reconciliation {
    let difference = invoice.total - computed.total;
    let energy_difference = invoice.energy.map(|e| e - computed.import);
    let rel = |a: f64, b: f64| {
        if b.abs() < 1e-9 {
            a.abs() < 1e-6
        } else {
            (a / b).abs() <= tolerance
        }
    };
    let matches = rel(difference.amount(), invoice.total.amount())
        && energy_difference.is_none_or(|d| rel(d.as_kwh(), invoice.energy.unwrap_or_default().as_kwh()));
    Reconciliation {
        invoice: invoice.clone(),
        computed,
        difference,
        energy_difference,
        matches,
    }
}

/// Fixed monthly costs implied by an invoice: total minus energy cost (when the invoice
/// states its energy and we know the energy price). Useful when the tariff's fees are not
/// configured.
pub fn implied_fixed_costs(invoice: &Invoice, energy_cost: Money) -> Option<Money> {
    (invoice.kind == InvoiceKind::Usage).then(|| invoice.total - energy_cost)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_within_tolerance() {
        let period = Interval::new(
            "2026-10-31T23:00:00Z".parse().unwrap(),
            "2026-11-30T23:00:00Z".parse().unwrap(),
        );
        let inv = Invoice {
            id: "inv_1".into(),
            number: Some("R-1".into()),
            period,
            kind: InvoiceKind::Usage,
            status: InvoiceStatus::Paid,
            energy: Some(Energy::kwh(600.0)),
            total: Money::units(200.0),
            currency: Some("EUR".into()),
            document: None,
        };
        let computed = CostSummary {
            period: Some(period),
            import: Energy::kwh(598.0),
            total: Money::units(198.5),
            ..Default::default()
        };
        let r = reconcile(&inv, computed.clone(), 0.02);
        assert!(r.matches);
        assert!((r.difference.amount() - 1.5).abs() < 1e-9);
        let r = reconcile(
            &inv,
            CostSummary {
                total: Money::units(150.0),
                ..computed
            },
            0.02,
        );
        assert!(!r.matches);
    }
}
