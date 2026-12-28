//! Subscription Billing Example – live projection via push-based subscriptions
//!
//! This example demonstrates a realistic CQRS flow with real-time projection
//! updates using the subscription API:
//!
//! - **Subscription aggregate** drives the customer lifecycle
//!   (activation/cancellation).
//! - **Invoice aggregate** handles billing and payments for a specific customer
//!   invoice.
//! - **`CustomerBillingProjection`** consumes events from *both* aggregates via
//!   a push-based subscription, maintaining a live in-memory dashboard that
//!   updates after every committed event.
//!
//! Key patterns demonstrated:
//!
//! - **`subscribe()` / `current()`** – the subscription maintains the
//!   projection in the background; `current()` reads the live read model with
//!   zero per-query replay cost and without draining the update stream.
//! - **Catch-up on start** – `start()` returns only after historical events are
//!   replayed, so the projection is current before commands execute.
//! - **Read-your-writes consistency** – writes use `*_tracked` repository
//!   methods and await the returned token, then read `current()`, which is then
//!   guaranteed to reflect the write.
//! - **Guard conditions from live state** – the command side reads `current()`
//!   to decide whether cancellation is safe — no event replay, no tracking how
//!   many events each command emitted.
//! - **Graceful shutdown** – `subscription.stop()` cleanly terminates the
//!   background task.

use std::{collections::HashMap, fmt};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, ApplyProjection, Create, DomainEvent, EventContext, Handle, HandleCreate,
    Projection, Repository, store::inmemory,
};

// =============================================================================
// Shared domain types
// =============================================================================

#[allow(clippy::struct_field_names)]
#[derive(Debug, Clone)]
pub struct EventMetadata {
    correlation_id: String,
    user_id: String,
}

// =============================================================================
// Subscription Aggregate
// =============================================================================

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubscriptionError {
    #[error("subscription already active")]
    AlreadyActive,
    #[error("cancelled subscription cannot be restarted")]
    Cancelled,
    #[error("only active subscriptions can be cancelled")]
    NotActive,
}

#[derive(Default, Serialize, Deserialize, Aggregate)]
#[aggregate(
    id = String,
    error = SubscriptionError,
    events(SubscriptionStarted, SubscriptionCancelled),
    create(SubscriptionStarted),
    kind = "subscription"
)]
pub struct Subscription {
    status: SubscriptionStatus,
    active_plan: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
enum SubscriptionStatus {
    Active,
    Cancelled,
    #[default]
    Inactive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "billing.subscription.started")]
pub struct SubscriptionStarted {
    pub plan_name: String,
    pub activated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "billing.subscription.cancelled")]
pub struct SubscriptionCancelled {
    pub reason: String,
    pub cancelled_at: String,
}

impl Apply<SubscriptionStarted> for Subscription {
    fn apply(&mut self, event: &SubscriptionStarted) {
        self.status = SubscriptionStatus::Active;
        self.active_plan = Some(event.plan_name.clone());
    }
}

impl Apply<SubscriptionCancelled> for Subscription {
    fn apply(&mut self, _event: &SubscriptionCancelled) {
        self.status = SubscriptionStatus::Cancelled;
    }
}

impl Create<SubscriptionStarted> for Subscription {
    fn create(event: &SubscriptionStarted) -> Self {
        let mut this = Self::default();
        <Self as Apply<SubscriptionStarted>>::apply(&mut this, event);
        this
    }
}

// Command structs for Subscription aggregate
#[derive(Debug)]
pub struct StartSubscription {
    pub plan_name: String,
    pub activated_at: String,
}

#[derive(Debug)]
pub struct CancelSubscription {
    pub reason: String,
    pub cancelled_at: String,
}

// Handle<C> implementations for each command
impl Handle<StartSubscription> for Subscription {
    type HandleError = Self::Error;

    fn handle(&self, command: &StartSubscription) -> Result<Vec<Self::Event>, Self::Error> {
        if self.status == SubscriptionStatus::Active {
            return Err(SubscriptionError::AlreadyActive);
        }
        if self.status == SubscriptionStatus::Cancelled {
            return Err(SubscriptionError::Cancelled);
        }
        Ok(vec![
            SubscriptionStarted {
                plan_name: command.plan_name.clone(),
                activated_at: command.activated_at.clone(),
            }
            .into(),
        ])
    }
}

impl HandleCreate<StartSubscription> for Subscription {
    type HandleCreateError = Self::Error;

    fn handle_create(
        command: &StartSubscription,
    ) -> Result<Vec<Self::Event>, Self::HandleCreateError> {
        Ok(vec![
            SubscriptionStarted {
                plan_name: command.plan_name.clone(),
                activated_at: command.activated_at.clone(),
            }
            .into(),
        ])
    }
}

impl Handle<CancelSubscription> for Subscription {
    type HandleError = Self::Error;

    fn handle(&self, command: &CancelSubscription) -> Result<Vec<Self::Event>, Self::Error> {
        if self.status != SubscriptionStatus::Active {
            return Err(SubscriptionError::NotActive);
        }
        Ok(vec![
            SubscriptionCancelled {
                reason: command.reason.clone(),
                cancelled_at: command.cancelled_at.clone(),
            }
            .into(),
        ])
    }
}

// =============================================================================
// Invoice Aggregate
// =============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InvoiceId {
    pub customer_id: String,
    pub invoice_number: String,
}

impl InvoiceId {
    pub fn new(customer_id: String, invoice_number: impl Into<String>) -> Self {
        Self {
            customer_id,
            invoice_number: invoice_number.into(),
        }
    }
}

impl fmt::Display for InvoiceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.customer_id, self.invoice_number)
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvoiceError {
    #[error("invoice already issued")]
    AlreadyIssued,
    #[error("invoice amount must be positive")]
    AmountNotPositive,
    #[error("invoice not issued yet")]
    NotIssued,
    #[error("invoice already settled")]
    AlreadySettled,
    #[error("payment must be positive")]
    PaymentNotPositive,
    #[error("payment ({payment}) exceeds outstanding balance ({outstanding})")]
    Overpayment { payment: i64, outstanding: i64 },
}

#[derive(Default, Serialize, Deserialize, Aggregate)]
#[aggregate(
    id = String,
    error = InvoiceError,
    events(InvoiceIssued, PaymentRecorded, InvoiceSettled),
    create(InvoiceIssued),
    kind = "invoice"
)]
pub struct Invoice {
    issued: bool,
    settled: bool,
    customer_id: Option<String>,
    amount_cents: i64,
    paid_cents: i64,
    due_date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "billing.invoice.issued")]
pub struct InvoiceIssued {
    pub customer_id: String,
    pub amount_cents: i64,
    pub due_date: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "billing.invoice.payment_recorded")]
pub struct PaymentRecorded {
    pub customer_id: String,
    pub amount_cents: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "billing.invoice.settled")]
pub struct InvoiceSettled {
    pub customer_id: String,
}

impl Apply<InvoiceIssued> for Invoice {
    fn apply(&mut self, event: &InvoiceIssued) {
        self.issued = true;
        self.customer_id = Some(event.customer_id.clone());
        self.amount_cents = event.amount_cents;
        self.due_date = Some(event.due_date.clone());
    }
}

impl Create<InvoiceIssued> for Invoice {
    fn create(event: &InvoiceIssued) -> Self {
        let mut this = Self::default();
        <Self as Apply<InvoiceIssued>>::apply(&mut this, event);
        this
    }
}

impl Apply<PaymentRecorded> for Invoice {
    fn apply(&mut self, event: &PaymentRecorded) {
        self.paid_cents += event.amount_cents;
    }
}

impl Apply<InvoiceSettled> for Invoice {
    fn apply(&mut self, _event: &InvoiceSettled) {
        self.settled = true;
    }
}

// Command structs for Invoice aggregate
#[derive(Debug)]
pub struct IssueInvoice {
    pub customer_id: String,
    pub amount_cents: i64,
    pub due_date: String,
}

#[derive(Debug)]
pub struct RecordPayment {
    pub amount_cents: i64,
}

// Handle<C> implementations for each command
impl Handle<IssueInvoice> for Invoice {
    type HandleError = Self::Error;

    fn handle(&self, command: &IssueInvoice) -> Result<Vec<Self::Event>, Self::Error> {
        if self.issued {
            return Err(InvoiceError::AlreadyIssued);
        }
        if command.amount_cents <= 0 {
            return Err(InvoiceError::AmountNotPositive);
        }
        Ok(vec![
            InvoiceIssued {
                customer_id: command.customer_id.clone(),
                amount_cents: command.amount_cents,
                due_date: command.due_date.clone(),
            }
            .into(),
        ])
    }
}

impl HandleCreate<IssueInvoice> for Invoice {
    type HandleCreateError = Self::Error;

    fn handle_create(command: &IssueInvoice) -> Result<Vec<Self::Event>, Self::HandleCreateError> {
        if command.amount_cents <= 0 {
            return Err(InvoiceError::AmountNotPositive);
        }
        Ok(vec![
            InvoiceIssued {
                customer_id: command.customer_id.clone(),
                amount_cents: command.amount_cents,
                due_date: command.due_date.clone(),
            }
            .into(),
        ])
    }
}

impl Handle<RecordPayment> for Invoice {
    type HandleError = Self::Error;

    fn handle(&self, command: &RecordPayment) -> Result<Vec<Self::Event>, Self::Error> {
        if !self.issued {
            return Err(InvoiceError::NotIssued);
        }
        if self.settled {
            return Err(InvoiceError::AlreadySettled);
        }
        if command.amount_cents <= 0 {
            return Err(InvoiceError::PaymentNotPositive);
        }
        let customer = self.customer_id.clone().ok_or(InvoiceError::NotIssued)?;
        let outstanding = self.amount_cents - self.paid_cents;
        if command.amount_cents > outstanding {
            return Err(InvoiceError::Overpayment {
                payment: command.amount_cents,
                outstanding,
            });
        }

        let mut events = vec![
            PaymentRecorded {
                customer_id: customer.clone(),
                amount_cents: command.amount_cents,
            }
            .into(),
        ];

        if command.amount_cents == outstanding {
            events.push(
                InvoiceSettled {
                    customer_id: customer,
                }
                .into(),
            );
        }

        Ok(events)
    }
}

// =============================================================================
// Projection: Customer Billing Dashboard
// =============================================================================

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CustomerSnapshot {
    pub active_plan: Option<String>,
    pub is_active: bool,
    pub outstanding_balance_cents: i64,
    pub last_invoice_due: Option<String>,
    pub last_correlation_id: String,
    pub last_updated_by: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Projection)]
#[projection(
    kind = "customer-billing",
    metadata = EventMetadata,
    events(
        SubscriptionStarted,
        SubscriptionCancelled,
        InvoiceIssued,
        PaymentRecorded,
        InvoiceSettled
    )
)]
pub struct CustomerBillingProjection {
    customers: HashMap<String, CustomerSnapshot>,
}

impl CustomerBillingProjection {
    fn touch_customer(&mut self, id: String) -> &mut CustomerSnapshot {
        self.customers.entry(id).or_default()
    }

    #[must_use]
    pub fn customer(&self, id: &str) -> Option<&CustomerSnapshot> {
        self.customers.get(id)
    }
}

impl ApplyProjection<SubscriptionStarted> for CustomerBillingProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &SubscriptionStarted,
    ) {
        let customer_id = ctx.aggregate_id;
        let snapshot = self.touch_customer(customer_id.to_owned());
        snapshot.active_plan = Some(event.plan_name.clone());
        snapshot.is_active = true;
        snapshot
            .last_correlation_id
            .clone_from(&ctx.metadata.correlation_id);
        snapshot.last_updated_by.clone_from(&ctx.metadata.user_id);
    }
}

impl ApplyProjection<SubscriptionCancelled> for CustomerBillingProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        _event: &SubscriptionCancelled,
    ) {
        let customer_id = ctx.aggregate_id;
        let snapshot = self.touch_customer(customer_id.to_owned());
        snapshot.is_active = false;
        snapshot
            .last_correlation_id
            .clone_from(&ctx.metadata.correlation_id);
        snapshot.last_updated_by.clone_from(&ctx.metadata.user_id);
    }
}

impl ApplyProjection<InvoiceIssued> for CustomerBillingProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &InvoiceIssued,
    ) {
        let snapshot = self.touch_customer(event.customer_id.clone());
        snapshot.outstanding_balance_cents += event.amount_cents;
        snapshot.last_invoice_due = Some(event.due_date.clone());
        snapshot
            .last_correlation_id
            .clone_from(&ctx.metadata.correlation_id);
        snapshot.last_updated_by.clone_from(&ctx.metadata.user_id);
    }
}

impl ApplyProjection<PaymentRecorded> for CustomerBillingProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &PaymentRecorded,
    ) {
        let snapshot = self.touch_customer(event.customer_id.clone());
        snapshot.outstanding_balance_cents =
            (snapshot.outstanding_balance_cents - event.amount_cents).max(0);
        snapshot
            .last_correlation_id
            .clone_from(&ctx.metadata.correlation_id);
        snapshot.last_updated_by.clone_from(&ctx.metadata.user_id);
    }
}

impl ApplyProjection<InvoiceSettled> for CustomerBillingProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &InvoiceSettled,
    ) {
        let snapshot = self.touch_customer(event.customer_id.clone());
        snapshot.outstanding_balance_cents = 0;
        snapshot
            .last_correlation_id
            .clone_from(&ctx.metadata.correlation_id);
        snapshot.last_updated_by.clone_from(&ctx.metadata.user_id);
    }
}

// =============================================================================
// Example usage
// =============================================================================

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store: inmemory::Store<String, EventMetadata> = inmemory::Store::new();
    let repository = Repository::new(store);

    // -------------------------------------------------------------------------
    // Start a live subscription BEFORE issuing commands.
    //
    // The subscription replays any historical events first (catch-up phase),
    // then transitions to processing live events as they are committed.
    // `start()` returns only after catch-up completes. The subscription
    // maintains the projection in the background; `current()` reads it.
    // -------------------------------------------------------------------------

    let subscription = repository
        .subscribe::<CustomerBillingProjection>(())
        .start()
        .await?;

    println!("Subscription caught up – ready to process commands.\n");

    // -------------------------------------------------------------------------
    // Execute commands. Each tracked write returns a consistency token naming
    // the exact commit. `subscription.read_after(token)` awaits that token,
    // then reads `current()` — which is then guaranteed to reflect the write,
    // with no event counting.
    // -------------------------------------------------------------------------

    let customer_id = String::from("ACME-001");
    let subscription_corr = format!("subscription/{}", customer_id.as_str());

    // 1. Activate the subscription
    let token = repository
        .create_tracked::<Subscription, StartSubscription>(
            &customer_id,
            &StartSubscription {
                plan_name: "Pro Annual".into(),
                activated_at: "2024-10-01".into(),
            },
            &EventMetadata {
                correlation_id: subscription_corr.clone(),
                user_id: "crm-system".to_owned(),
            },
        )
        .await?;
    print_dashboard(&subscription.read_after(token).await?, "  [live]");

    // 2. Issue an invoice
    let invoice_id = InvoiceId::new(customer_id.clone(), "2024-INV-1001");
    let invoice_stream_id = invoice_id.to_string();
    let invoice_corr = format!("invoice/{}", invoice_id.invoice_number);

    let token = repository
        .create_tracked::<Invoice, IssueInvoice>(
            &invoice_stream_id,
            &IssueInvoice {
                customer_id: customer_id.clone(),
                amount_cents: 12_000,
                due_date: "2024-11-01".into(),
            },
            &EventMetadata {
                correlation_id: invoice_corr.clone(),
                user_id: "billing-engine".to_owned(),
            },
        )
        .await?;
    print_dashboard(&subscription.read_after(token).await?, "  [live]");

    // 3. Record a partial payment
    let token = repository
        .update_tracked::<Invoice, RecordPayment>(
            &invoice_stream_id,
            &RecordPayment {
                amount_cents: 5_000,
            },
            &EventMetadata {
                correlation_id: invoice_corr.clone(),
                user_id: "payments-service".to_owned(),
            },
        )
        .await?;
    print_dashboard(&subscription.read_after(token).await?, "  [live]");

    // 4. Record remaining balance (triggers InvoiceSettled)
    let token = repository
        .update_tracked::<Invoice, RecordPayment>(
            &invoice_stream_id,
            &RecordPayment {
                amount_cents: 7_000,
            },
            &EventMetadata {
                correlation_id: invoice_corr,
                user_id: "payments-service".to_owned(),
            },
        )
        .await?;
    // The final payment appends `PaymentRecorded` and `InvoiceSettled`, but the
    // caller never has to know that: awaiting the token covers the whole
    // commit.
    let dashboard = subscription.read_after(token).await?;
    print_dashboard(&dashboard, "  [live]");

    // -------------------------------------------------------------------------
    // Guard: read the live read model before allowing cancellation.
    //
    // `current()` already reflects every committed write above, so this is a
    // plain in-memory read — no event replay, no Mutex, no event counting.
    // -------------------------------------------------------------------------

    let can_cancel = dashboard
        .customer(&customer_id)
        .is_some_and(|snapshot| snapshot.outstanding_balance_cents == 0);

    if can_cancel {
        println!("\nBalance is zero – proceeding with cancellation.");
        let token = repository
            .update_tracked::<Subscription, CancelSubscription>(
                &customer_id,
                &CancelSubscription {
                    reason: "customer requested cancellation".into(),
                    cancelled_at: "2024-12-31".into(),
                },
                &EventMetadata {
                    correlation_id: subscription_corr,
                    user_id: "crm-system".to_owned(),
                },
            )
            .await?;
        print_dashboard(&subscription.read_after(token).await?, "  [live]");
    } else {
        println!("\nSubscription not cancelled – outstanding balance detected.");
    }

    // -------------------------------------------------------------------------
    // Print the final state from the live read model, then shut down.
    // -------------------------------------------------------------------------

    println!("\n=== Final Dashboard State ===");
    print_dashboard(&subscription.current(), "");

    // Graceful shutdown: stop the subscription and wait for its task to finish.
    subscription.stop().await?;
    println!("Subscription stopped.");

    Ok(())
}

fn print_dashboard(projection: &CustomerBillingProjection, prefix: &str) {
    for (customer, snapshot) in &projection.customers {
        println!("{prefix}Customer: {customer}");
        println!(
            "{prefix}  Active Plan: {}",
            snapshot.active_plan.as_deref().unwrap_or("none")
        );
        println!(
            "{prefix}  Status: {}",
            if snapshot.is_active {
                "active"
            } else {
                "inactive"
            }
        );
        #[allow(clippy::cast_precision_loss)]
        {
            println!(
                "{prefix}  Outstanding Balance: ${:.2}",
                snapshot.outstanding_balance_cents as f64 / 100.0
            );
        }
        if let Some(due) = &snapshot.last_invoice_due {
            println!("{prefix}  Last Invoice Due: {due}");
        }
        println!(
            "{prefix}  Last Correlation ID: {}",
            snapshot.last_correlation_id
        );
    }
}
