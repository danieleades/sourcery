//! Inventory Report Example - Pure Events with Composite IDs
//!
//! Demonstrates the event envelope pattern with pure domain events and
//! composite aggregate IDs, using the `#[derive(Aggregate)]` macro and the
//! `ProjectionFilters` trait.
//! - **Product aggregate**: Manages inventory with simple string IDs (SKU)
//! - **Sale aggregate**: Records sales with composite IDs (`SaleId {
//!   product_sku, sale_number }`)
//! - **`InventoryReport` projection**: Correlates events across aggregates via
//!   envelope metadata
//!
//! Key architectural points:
//! - **Pure events**: Domain events contain no persistence metadata
//! - **Composite IDs**: `SaleId` is a type-safe domain type that serialises to
//!   string for storage
//! - **Shared ID type**: All aggregates in a store must share the same ID type
//!   (`String`), but domain code can use stronger types like `SaleId` that
//!   convert to/from the storage format
//! - **`ApplyProjection` + `ProjectionFilters`**: Projections access
//!   `aggregate_kind`, `aggregate_id`, and metadata
//! - **External IDs**: Aggregates treat IDs as infrastructure metadata supplied
//!   by the repository

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, ApplyProjection, Create, DomainEvent, EventContext, Handle, HandleCreate,
    Repository, store::inmemory,
};

// =============================================================================
// Product Aggregate - PURE EVENTS (no IDs embedded)
// =============================================================================

// Commands for the product aggregate
#[derive(Debug)]
pub struct Restock {
    pub quantity: i64,
    pub unit_price_cents: i64,
}

#[derive(Debug)]
pub struct AdjustInventory {
    pub quantity_delta: i64,
    pub reason: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProductError {
    #[error("quantity must be positive")]
    QuantityNotPositive,
    #[error("adjustment would result in negative inventory: {0}")]
    NegativeInventory(i64),
}

#[derive(Default, Serialize, Deserialize, Aggregate)]
#[aggregate(id = String, error = ProductError, events(ProductRestocked, InventoryAdjusted), create(ProductRestocked))]
pub struct Product {
    // No SKU field! The ID is external metadata
    quantity: i64,
    unit_price_cents: i64,
}

impl Create<ProductRestocked> for Product {
    fn create(event: &ProductRestocked) -> Self {
        Self {
            quantity: event.quantity,
            unit_price_cents: event.unit_price_cents,
        }
    }
}

// Pure domain events - no infrastructure data
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "inventory.product.restocked")]
pub struct ProductRestocked {
    pub quantity: i64,
    pub unit_price_cents: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "inventory.product.adjusted")]
pub struct InventoryAdjusted {
    pub quantity_delta: i64,
    pub reason: String,
}

impl Apply<ProductRestocked> for Product {
    fn apply(&mut self, event: &ProductRestocked) {
        self.quantity += event.quantity;
        self.unit_price_cents = event.unit_price_cents;
    }
}

impl Apply<InventoryAdjusted> for Product {
    fn apply(&mut self, event: &InventoryAdjusted) {
        self.quantity += event.quantity_delta;
    }
}

// Handle<C> implementations for each command
impl Handle<Restock> for Product {
    type HandleError = Self::Error;

    fn handle(&self, command: &Restock) -> Result<Vec<Self::Event>, Self::Error> {
        if command.quantity <= 0 {
            return Err(ProductError::QuantityNotPositive);
        }
        Ok(vec![
            ProductRestocked {
                quantity: command.quantity,
                unit_price_cents: command.unit_price_cents,
            }
            .into(),
        ])
    }
}

impl HandleCreate<Restock> for Product {
    type HandleCreateError = Self::Error;

    fn handle_create(command: &Restock) -> Result<Vec<Self::Event>, Self::HandleCreateError> {
        if command.quantity <= 0 {
            return Err(ProductError::QuantityNotPositive);
        }
        Ok(vec![
            ProductRestocked {
                quantity: command.quantity,
                unit_price_cents: command.unit_price_cents,
            }
            .into(),
        ])
    }
}

impl Handle<AdjustInventory> for Product {
    type HandleError = Self::Error;

    fn handle(&self, command: &AdjustInventory) -> Result<Vec<Self::Event>, Self::Error> {
        let new_quantity = self.quantity + command.quantity_delta;
        if new_quantity < 0 {
            return Err(ProductError::NegativeInventory(new_quantity));
        }
        Ok(vec![
            InventoryAdjusted {
                quantity_delta: command.quantity_delta,
                reason: command.reason.clone(),
            }
            .into(),
        ])
    }
}

// =============================================================================
// Sale Aggregate - PURE EVENTS with Composite ID
// =============================================================================

/// Composite ID for Sale aggregate
///
/// Encodes both the product SKU and sale number. The product SKU embedded in
/// the ID allows projections to correlate sale events with product inventory
/// without polluting the event data with cross-aggregate references.
///
/// The ID is serialised as `"{product_sku}::{sale_number}"` for storage.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct SaleId {
    pub product_sku: String,
    pub sale_number: String,
}

impl std::fmt::Display for SaleId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}::{}", self.product_sku, self.sale_number)
    }
}

impl From<SaleId> for String {
    fn from(id: SaleId) -> Self {
        format!("{}::{}", id.product_sku, id.sale_number)
    }
}

impl TryFrom<String> for SaleId {
    type Error = String;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        let parts: Vec<&str> = s.split("::").collect();
        if parts.len() != 2 {
            return Err(format!(
                "Invalid SaleId format: expected 'sku::number', got '{s}'"
            ));
        }
        Ok(Self {
            product_sku: parts[0].to_string(),
            sale_number: parts[1].to_string(),
        })
    }
}

// Commands for the sale aggregate
#[derive(Debug)]
pub struct CompleteSale {
    pub quantity: i64,
    pub sale_price_cents: i64,
}

#[derive(Debug)]
pub struct RefundSale {
    pub amount_cents: i64,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SaleError {
    #[error("sale quantity must be positive")]
    QuantityNotPositive,
    #[error("refund amount must be positive")]
    RefundNotPositive,
}

#[derive(Default, Serialize, Deserialize, Aggregate)]
#[aggregate(id = String, error = SaleError, events(SaleCompleted, SaleRefunded), create(SaleCompleted))]
pub struct Sale {
    total_cents: i64,
}

impl Create<SaleCompleted> for Sale {
    fn create(event: &SaleCompleted) -> Self {
        Self {
            total_cents: event.quantity * event.sale_price_cents,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "sales.sale.completed")]
pub struct SaleCompleted {
    pub quantity: i64,
    pub sale_price_cents: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "sales.sale.refunded")]
pub struct SaleRefunded {
    pub amount_cents: i64,
}

impl Apply<SaleCompleted> for Sale {
    fn apply(&mut self, event: &SaleCompleted) {
        self.total_cents += event.quantity * event.sale_price_cents;
    }
}

impl Apply<SaleRefunded> for Sale {
    fn apply(&mut self, event: &SaleRefunded) {
        self.total_cents -= event.amount_cents;
    }
}

impl Handle<CompleteSale> for Sale {
    type HandleError = Self::Error;

    fn handle(&self, command: &CompleteSale) -> Result<Vec<Self::Event>, Self::Error> {
        if command.quantity <= 0 {
            return Err(SaleError::QuantityNotPositive);
        }
        Ok(vec![
            SaleCompleted {
                quantity: command.quantity,
                sale_price_cents: command.sale_price_cents,
            }
            .into(),
        ])
    }
}

impl HandleCreate<CompleteSale> for Sale {
    type HandleCreateError = Self::Error;

    fn handle_create(command: &CompleteSale) -> Result<Vec<Self::Event>, Self::HandleCreateError> {
        if command.quantity <= 0 {
            return Err(SaleError::QuantityNotPositive);
        }
        Ok(vec![
            SaleCompleted {
                quantity: command.quantity,
                sale_price_cents: command.sale_price_cents,
            }
            .into(),
        ])
    }
}

impl Handle<RefundSale> for Sale {
    type HandleError = Self::Error;

    fn handle(&self, command: &RefundSale) -> Result<Vec<Self::Event>, Self::Error> {
        if command.amount_cents <= 0 {
            return Err(SaleError::RefundNotPositive);
        }
        Ok(vec![
            SaleRefunded {
                amount_cents: command.amount_cents,
            }
            .into(),
        ])
    }
}

// =============================================================================
// Projection with centralized filter configuration
// =============================================================================

#[derive(Debug, Default, sourcery::Projection)]
#[projection(events(ProductRestocked, InventoryAdjusted, SaleCompleted, SaleRefunded))]
pub struct InventoryReport {
    pub total_products_restocked: i64,
    pub total_items_in_stock: i64,
    pub total_inventory_value_cents: i64,
    pub total_sales_completed: i64,
    pub total_sales_revenue_cents: i64,
    pub total_refunds_cents: i64,
    pub products_by_sku: HashMap<String, ProductStats>,
}

#[derive(Debug, Default, Clone)]
pub struct ProductStats {
    pub quantity: i64,
    pub unit_price_cents: i64,
    pub times_restocked: i64,
    pub units_sold: i64,
}

// ApplyProjection implementations - for events that need stream context
impl ApplyProjection<ProductRestocked> for InventoryReport {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &ProductRestocked,
    ) {
        // aggregate_id already has the "product::" prefix stripped
        let sku = ctx.aggregate_id;

        self.total_products_restocked += 1;
        self.total_items_in_stock += event.quantity;
        self.total_inventory_value_cents += event.quantity * event.unit_price_cents;

        let stats = self.products_by_sku.entry(sku.clone()).or_default();
        stats.quantity += event.quantity;
        stats.unit_price_cents = event.unit_price_cents;
        stats.times_restocked += 1;
    }
}

impl ApplyProjection<InventoryAdjusted> for InventoryReport {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &InventoryAdjusted,
    ) {
        // aggregate_id already has the "product::" prefix stripped
        let sku = ctx.aggregate_id;

        self.total_items_in_stock += event.quantity_delta;

        let stats = self.products_by_sku.entry(sku.clone()).or_default();
        let old_value = stats.quantity * stats.unit_price_cents;
        stats.quantity += event.quantity_delta;
        let new_value = stats.quantity * stats.unit_price_cents;
        self.total_inventory_value_cents += new_value - old_value;
    }
}

// ApplyProjection implementation - extract product SKU from composite ID
impl ApplyProjection<SaleCompleted> for InventoryReport {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &SaleCompleted,
    ) {
        // Parse the composite ID to extract product SKU
        // Format: "{product_sku}::{sale_number}"
        let sale_id = SaleId::try_from(ctx.aggregate_id.clone())
            .expect("aggregate_id should be valid SaleId format");
        let sku = &sale_id.product_sku;

        self.total_sales_completed += 1;
        let sale_amount = event.quantity * event.sale_price_cents;
        self.total_sales_revenue_cents += sale_amount;

        if let Some(stats) = self.products_by_sku.get_mut(sku) {
            let value_reduction = event.quantity * stats.unit_price_cents;
            self.total_items_in_stock -= event.quantity;
            self.total_inventory_value_cents -= value_reduction;
            stats.quantity -= event.quantity;
            stats.units_sold += event.quantity;
        }
    }
}

impl ApplyProjection<SaleRefunded> for InventoryReport {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &SaleRefunded,
    ) {
        self.total_refunds_cents += event.amount_cents;
        self.total_sales_revenue_cents -= event.amount_cents;
    }
}

// =============================================================================
// Example Usage
// =============================================================================

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = inmemory::Store::new();
    let repository = Repository::new(store);

    println!("=== Inventory Management System ===\n");

    // Restock products
    println!("1. Restocking products...");
    repository
        .create::<Product, Restock>(
            &"WIDGET-001".to_string(),
            &Restock {
                quantity: 100,
                unit_price_cents: 2500,
            },
            &(),
        )
        .await?;

    repository
        .create::<Product, Restock>(
            &"GADGET-002".to_string(),
            &Restock {
                quantity: 50,
                unit_price_cents: 5000,
            },
            &(),
        )
        .await?;

    // Make sales - using type-safe composite SaleId that encodes product
    // reference
    println!("2. Processing sales...");

    // Create typed SaleIds for type safety and clarity in domain code
    let sale1_id = SaleId {
        product_sku: "WIDGET-001".to_string(),
        sale_number: "001".to_string(),
    };
    let sale2_id = SaleId {
        product_sku: "GADGET-002".to_string(),
        sale_number: "002".to_string(),
    };

    // Convert to String for storage (via Display impl)
    repository
        .create::<Sale, CompleteSale>(
            &sale1_id.to_string(),
            &CompleteSale {
                quantity: 10,
                sale_price_cents: 2500,
            },
            &(),
        )
        .await?;

    repository
        .create::<Sale, CompleteSale>(
            &sale2_id.to_string(),
            &CompleteSale {
                quantity: 5,
                sale_price_cents: 5000,
            },
            &(),
        )
        .await?;

    // Adjust inventory
    println!("3. Adjusting inventory for damaged goods...");
    repository
        .update::<Product, AdjustInventory>(
            &"WIDGET-001".to_string(),
            &AdjustInventory {
                quantity_delta: -3,
                reason: "damaged in warehouse".to_string(),
            },
            &(),
        )
        .await?;

    // Process refund
    println!("4. Processing refund...");
    repository
        .update::<Sale, RefundSale>(
            &sale1_id.to_string(),
            &RefundSale { amount_cents: 5000 },
            &(),
        )
        .await?;

    // Additional restocking
    println!("5. Additional restocking...");
    repository
        .update::<Product, Restock>(
            &"WIDGET-001".to_string(),
            &Restock {
                quantity: 25,
                unit_price_cents: 2500,
            },
            &(),
        )
        .await?;

    // Load global report
    println!("\n6. Loading global inventory report...\n");
    let report = repository.load_projection::<InventoryReport>(&()).await?;

    // Display report
    println!("=== INVENTORY REPORT ===");
    println!(
        "Total Products Restocked: {}",
        report.total_products_restocked
    );
    println!("Total Items In Stock: {}", report.total_items_in_stock);
    println!(
        "Total Inventory Value: ${:.2}",
        report.total_inventory_value_cents as f64 / 100.0
    );
    println!("Total Sales Completed: {}", report.total_sales_completed);
    println!(
        "Total Sales Revenue: ${:.2}",
        report.total_sales_revenue_cents as f64 / 100.0
    );
    println!(
        "Total Refunds: ${:.2}",
        report.total_refunds_cents as f64 / 100.0
    );

    println!("\nProduct Stats by SKU:");
    for (sku, stats) in &report.products_by_sku {
        println!("  - {sku}:");
        println!("      Quantity: {}", stats.quantity);
        println!("      Unit price (cents): {}", stats.unit_price_cents);
        println!("      Times restocked: {}", stats.times_restocked);
        println!("      Units sold: {}", stats.units_sold);
    }

    Ok(())
}
