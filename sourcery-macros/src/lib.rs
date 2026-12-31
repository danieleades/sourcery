// These lints are triggered by darling's generated code for
// `#[darling(default)]`.
#![allow(clippy::option_if_let_else)]
#![allow(clippy::needless_continue)]

use darling::{
    FromDeriveInput, FromField, FromMeta, ast,
    util::{Flag, Ignored, PathList},
};
use heck::ToUpperCamelCase;
use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{ToTokens, quote, quote_spanned};
use syn::{DeriveInput, Ident, Path, parse_macro_input, parse_quote, spanned::Spanned};

#[allow(clippy::doc_markdown, reason = "false positive")]
/// Build a PascalCase enum variant name from a type path.
fn path_to_pascal_ident(path: &Path) -> Ident {
    let combined = path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("_");
    let pascal = combined.to_upper_camel_case();
    let span = path
        .segments
        .last()
        .map_or_else(proc_macro2::Span::call_site, |segment| segment.ident.span());
    Ident::new(&pascal, span)
}

/// Parse `key = Type` meta items into a `syn::Type`.
fn parse_name_value_type(item: &syn::Meta) -> darling::Result<syn::Type> {
    let error = || darling::Error::unsupported_shape("expected `key = Type`");
    let syn::Meta::NameValue(nv) = item else {
        return Err(error());
    };
    syn::parse2(nv.value.to_token_stream()).map_err(|_| error())
}

/// Wrapper for `syn::Path` that parses from `key = Type` syntax.
#[derive(Debug, Clone)]
struct TypePath(Path);

impl FromMeta for TypePath {
    fn from_meta(item: &syn::Meta) -> darling::Result<Self> {
        let ty = parse_name_value_type(item)?;
        match ty {
            syn::Type::Path(type_path) if type_path.qself.is_none() => Ok(Self(type_path.path)),
            _ => Err(darling::Error::unsupported_shape("expected `key = Type`")),
        }
    }
}

/// Wrapper for `syn::Type` that parses from `key = Type` syntax.
#[derive(Debug, Clone)]
struct TypeExpr(syn::Type);

impl FromMeta for TypeExpr {
    fn from_meta(item: &syn::Meta) -> darling::Result<Self> {
        parse_name_value_type(item).map(Self)
    }
}

/// Returns the type given in an attribute, or the default.
fn type_or(ty: Option<TypeExpr>, default: fn() -> syn::Type) -> syn::Type {
    ty.map_or_else(default, |ty| ty.0)
}

/// Configuration for the `#[aggregate(...)]` attribute.
#[derive(Debug, FromDeriveInput)]
#[darling(attributes(aggregate), supports(struct_any))]
struct AggregateArgs {
    ident: Ident,
    vis: syn::Visibility,
    kind: String,
    id: TypePath,
    /// Event types that can come later in a stream, handled by `Apply<E>`.
    #[darling(default)]
    events: PathList,
    #[darling(default)]
    event_enum: Option<String>,
    #[darling(default)]
    derives: Option<PathList>,
    /// Event types that can start a stream, handled by `Create<E>`.
    ///
    /// When absent, any event can, using `Default::default()` + `apply`
    /// (requires `Self: Default`).
    #[darling(default)]
    create: PathList,
}

/// Configuration for the `#[projection(...)]` attribute.
#[derive(Debug, FromDeriveInput)]
#[darling(attributes(projection), supports(struct_any))]
struct ProjectionArgs {
    ident: Ident,
    kind: String,
    #[darling(default)]
    aggregate_id: Option<TypeExpr>,
    #[darling(default)]
    aggregate: Option<TypeExpr>,
    #[darling(default)]
    metadata: Option<TypeExpr>,
    #[darling(default)]
    events: PathList,
}

/// Configuration for the `#[reactor(...)]` attribute.
#[derive(Debug, FromDeriveInput)]
#[darling(attributes(reactor), supports(any))]
struct ReactorArgs {
    ident: Ident,
    data: ast::Data<Ignored, ReactorField>,
    kind: String,
    #[darling(default)]
    aggregate_id: Option<TypeExpr>,
    #[darling(default)]
    metadata: Option<TypeExpr>,
    events: PathList,
}

/// Configuration for the `#[reactor(...)]` attribute on a field.
#[derive(Debug, FromField)]
#[darling(attributes(reactor))]
struct ReactorField {
    ident: Option<Ident>,
    ty: syn::Type,
    /// Whether this field tells apart reactors of the same type.
    instance_id: Flag,
}

/// Configuration for the `#[event(...)]` attribute.
#[derive(Debug, FromDeriveInput)]
#[darling(attributes(event), supports(any))]
struct EventArgs {
    ident: Ident,
    kind: String,
}

/// Captures the event type path and its generated enum variant identifier.
struct EventSpec<'a> {
    path: &'a Path,
    variant: Ident,
}

impl<'a> EventSpec<'a> {
    /// Build an event spec from a type path.
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            variant: path_to_pascal_ident(path),
        }
    }
}

/// Parse derive input with darling and render errors as tokens.
fn parse_or_error<T, F>(input: &DeriveInput, f: F) -> TokenStream2
where
    T: FromDeriveInput,
    F: FnOnce(T) -> TokenStream2,
{
    match T::from_derive_input(input) {
        Ok(args) => f(args),
        Err(err) => err.write_errors(),
    }
}

/// Derives the `Aggregate` trait for a struct.
///
/// This macro generates:
/// - `{Struct}Event`, an enum of all the aggregate's event types
/// - With `create(...)`, also `{Struct}CreationEvent` and
///   `{Struct}UpdateEvent`, for the events in each list. Without `events(...)`,
///   nothing can come later, so the second one is `!` instead
/// - `event::Kind` trait implementation for runtime kind dispatch
/// - `Decode` trait implementation for event deserialisation
/// - `From<E>` implementations for each event type
/// - `Aggregate` trait implementation that dispatches to `Create<E>` and
///   `Apply<E>`
///
/// **Note:** Commands are handled via individual `Handle<C>` trait
/// implementations. No command enum is generated - use
/// `update::<Aggregate>(&id, &metadata).execute(&command)`.
///
/// # Attributes
///
/// ## Required
/// - `kind = "name"` - Aggregate type identifier. Its streams are saved under
///   this name, so it must never change, whereas a struct may be renamed
/// - `id = Type` - Aggregate ID type
///
/// ## Events
/// Each list says where in a stream an event can come. Between them, they must
/// have every type that a stream contains.
/// - `create(Type1, Type2, ...)` - Events that can come first, dispatched to
///   `Create<E>`
/// - `events(Type1, Type2, ...)` - Events that can come later, dispatched to
///   `Apply<E>`
///
/// An event that can do both goes in both lists. If any event can come first,
/// leave out `create(...)`: the aggregate starts from `Default` and applies it.
///
/// ## Optional
/// - `event_enum = "Name"` - Override generated event enum name (default:
///   `{Struct}Event`)
/// - `derives(Trait1, Trait2, ...)` - Additional derives for the generated
///   event enum. Always includes `Clone` and `serde::Serialize`. Common
///   additions: `Debug`, `PartialEq`, `Eq`
///
/// # Example
///
/// ```ignore
/// #[derive(Aggregate)]
/// #[aggregate(
///     kind = "account",
///     id = String,
///     create(AccountOpened),
///     events(FundsDeposited, FundsWithdrawn),
///     derives(Debug, PartialEq, Eq)
/// )]
/// pub struct Account {
///     balance: i64,
/// }
/// ```
#[proc_macro_derive(Aggregate, attributes(aggregate))]
pub fn derive_aggregate(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    derive_aggregate_impl(&input).into()
}

/// Internal entry point that returns tokens for the aggregate derive.
fn derive_aggregate_impl(input: &DeriveInput) -> TokenStream2 {
    parse_or_error::<AggregateArgs, _>(input, |args| generate_aggregate_impl(args, input))
}

/// Generate an enum over `specs`, with everything needed to save and load it.
fn generate_event_enum(
    name: &Ident,
    description: &str,
    struct_name: &Ident,
    vis: &syn::Visibility,
    derives: &TokenStream2,
    specs: &[&EventSpec<'_>],
) -> TokenStream2 {
    let event_types: Vec<&Path> = specs.iter().map(|spec| spec.path).collect();
    let variant_names: Vec<&Ident> = specs.iter().map(|spec| &spec.variant).collect();

    quote! {
        #[doc = concat!(#description, " the [`", stringify!(#struct_name), "`] aggregate.")]
        #derives
        #vis enum #name {
            #(
                #[doc = concat!("[`", stringify!(#event_types), "`]")]
                #variant_names(#event_types)
            ),*
        }

        impl ::sourcery::event::Kind for #name {
            fn kind(&self) -> &'static str {
                match *self {
                    #(Self::#variant_names(_) => <#event_types as ::sourcery::DomainEvent>::KIND),*
                }
            }
        }

        impl ::serde::Serialize for #name {
            fn serialize<S>(&self, serializer: S) -> ::core::result::Result<S::Ok, S::Error>
            where
                S: ::serde::Serializer,
            {
                match *self {
                    #(Self::#variant_names(ref inner) => ::serde::Serialize::serialize(inner, serializer)),*
                }
            }
        }

        impl ::sourcery::event::Decode for #name {
            const KINDS: &'static [&'static str] = &[#(<#event_types as ::sourcery::DomainEvent>::KIND),*];

            fn from_stored<S: ::sourcery::event::Store>(
                stored: &::sourcery::event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
                store: &S,
            ) -> ::core::result::Result<Self, ::sourcery::event::DecodeError<S::Error>> {
                match stored.kind.as_str() {
                    #(<#event_types as ::sourcery::DomainEvent>::KIND => Ok(Self::#variant_names(
                        store.decode_event(stored).map_err(::sourcery::event::DecodeError::Store)?
                    )),)*
                    _ => Err(::sourcery::event::DecodeError::UnexpectedKind {
                        kind: stored.kind.clone(),
                        expected: Self::KINDS,
                    }),
                }
            }
        }

        #(
            impl From<#event_types> for #name {
                fn from(event: #event_types) -> Self {
                    Self::#variant_names(event)
                }
            }
        )*
    }
}

/// Generate the conversion from the enum of one list to the enum of all events.
fn generate_conversion(name: &Ident, all: &Ident, specs: &[EventSpec<'_>]) -> TokenStream2 {
    let variants = specs.iter().map(|spec| &spec.variant);
    quote! {
        impl From<#name> for #all {
            fn from(event: #name) -> Self {
                match event {
                    #(#name::#variants(inner) => Self::#variants(inner)),*
                }
            }
        }
    }
}

/// Generate the aggregate derive implementation tokens.
fn generate_aggregate_impl(args: AggregateArgs, input: &DeriveInput) -> TokenStream2 {
    let create_specs: Vec<EventSpec<'_>> = args.create.iter().map(EventSpec::new).collect();
    let update_specs: Vec<EventSpec<'_>> = args.events.iter().map(EventSpec::new).collect();
    // An event in both lists is one variant.
    let event_specs: Vec<&EventSpec<'_>> = create_specs
        .iter()
        .chain(
            update_specs
                .iter()
                .filter(|spec| !args.create.contains(spec.path)),
        )
        .collect();

    if event_specs.is_empty() {
        return darling::Error::custom(
            "list at least one event type in events(...) or create(...)",
        )
        .with_span(&input.ident)
        .write_errors();
    }

    let struct_name = &args.ident;
    let id_type = &args.id.0;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let kind = args.kind;

    let event_name = args.event_enum.map_or_else(
        || Ident::new(&format!("{struct_name}Event"), struct_name.span()),
        |name| Ident::new(&name, struct_name.span()),
    );

    // Build derives list - always include Clone, add user-specified traits
    let user_derives = args.derives.unwrap_or_default();
    let derives = quote! { #[derive(Clone, #(#user_derives),*)] };
    let event_enum = |name: &Ident, description: &str, specs: &[&EventSpec<'_>]| {
        generate_event_enum(name, description, struct_name, &args.vis, &derives, specs)
    };

    let all_events = event_enum(&event_name, "Any event of", &event_specs);

    // Without `create(...)`, any event can come at any point, so one type is
    // enough.
    let (creation_event, update_event, narrower_events, create_body) = if create_specs.is_empty() {
        let body = quote! {
            let mut this = <Self as ::core::default::Default>::default();
            <Self as ::sourcery::Aggregate>::apply_event(&mut this, event);
            this
        };
        (quote!(#event_name), quote!(#event_name), None, body)
    } else {
        let creation_name = Ident::new(&format!("{struct_name}CreationEvent"), struct_name.span());
        let update_name = Ident::new(&format!("{struct_name}UpdateEvent"), struct_name.span());
        let narrower_enum = |name: &Ident, description: &str, specs: &[EventSpec<'_>]| {
            let narrower = event_enum(name, description, &specs.iter().collect::<Vec<_>>());
            let conversion = generate_conversion(name, &event_name, specs);
            quote! { #narrower #conversion }
        };
        let creation_enum =
            narrower_enum(&creation_name, "The events that can create", &create_specs);
        let (update_event, update_enum) = if update_specs.is_empty() {
            let conversion = quote! {
                impl From<!> for #event_name {
                    fn from(never: !) -> Self {
                        never
                    }
                }
            };
            (quote!(!), conversion)
        } else {
            let update_enum =
                narrower_enum(&update_name, "The events that can update", &update_specs);
            (quote!(#update_name), update_enum)
        };
        let types = create_specs.iter().map(|spec| spec.path);
        let variants = create_specs.iter().map(|spec| &spec.variant);
        let body = quote! {
            match event {
                #(#creation_name::#variants(e) => <Self as ::sourcery::Create<#types>>::create(e)),*
            }
        };
        (
            quote!(#creation_name),
            update_event,
            Some(quote! { #creation_enum #update_enum }),
            body,
        )
    };

    let update_variants = update_specs.iter().map(|spec| &spec.variant);

    quote! {
        #all_events
        #narrower_events

        impl #impl_generics ::sourcery::Aggregate for #struct_name #ty_generics #where_clause {
            const KIND: &'static str = #kind;
            type Event = #event_name;
            type CreationEvent = #creation_event;
            type UpdateEvent = #update_event;
            type Id = #id_type;

            fn from_first_event(event: &Self::CreationEvent) -> Self {
                #create_body
            }

            fn apply_event(&mut self, event: &Self::UpdateEvent) {
                match *event {
                    #(#update_event::#update_variants(ref e) => ::sourcery::Apply::apply(self, e)),*
                }
            }
        }
    }
}

/// Derives the `Projection` trait for a struct.
///
/// Generates a complete `Projection` impl including `KIND`, associated types,
/// `init()`, and `filters()`. Uses `Default` for `init()`, so the struct must
/// implement `Default`.
///
/// By default, the projection has a single instance (`InstanceId = ()`) and
/// reads every event of the listed types. With `aggregate = Type`, it has one
/// instance per aggregate, which only reads that aggregate's events. For
/// anything else, such as an instance that follows several aggregates,
/// implement `Projection` manually.
///
/// # Attributes
///
/// ## Required
/// - `kind = "name"` - Projection type identifier. Its snapshots are saved
///   under this name, so no other projection may use it
///
/// ## Optional
/// - `events(Event1, Event2, ...)` - Subscribe to these event types.
/// - `aggregate = Type` - Only read events from the aggregate whose ID is the
///   instance ID. Without `events(...)`, reads all of its events through
///   `ApplyProjection<Type::Event>`.
/// - `aggregate_id = Type` - Override `Projection::AggregateId` (default:
///   `String`)
/// - `metadata = Type` - Override `Projection::Metadata` (default: `()`)
///
/// # Example
///
/// ```ignore
/// #[derive(Default, Projection)]
/// #[projection(kind = "account-ledger", events(FundsDeposited))]
/// pub struct AccountLedger {
///     total: i64,
/// }
/// ```
#[proc_macro_derive(Projection, attributes(projection))]
pub fn derive_projection(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    derive_projection_impl(&input).into()
}

/// Internal entry point that returns tokens for the projection derive.
fn derive_projection_impl(input: &DeriveInput) -> TokenStream2 {
    parse_or_error::<ProjectionArgs, _>(input, |args| generate_projection_impl(args, input))
}

/// Generate the projection derive implementation tokens.
fn generate_projection_impl(args: ProjectionArgs, input: &DeriveInput) -> TokenStream2 {
    let struct_name = &args.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let kind = args.kind;

    let aggregate_id_ty = type_or(args.aggregate_id, || parse_quote!(String));
    let metadata_ty = type_or(args.metadata, || parse_quote!(()));
    let events: Vec<&Path> = args.events.iter().collect();

    let (instance_id_ty, filters) = match args.aggregate {
        None => (
            quote! { () },
            quote! { ::sourcery::projection::Filters::new() #(.event::<#events>())* },
        ),
        Some(TypeExpr(aggregate)) => {
            let aggregate_ty = quote! { <#aggregate as ::sourcery::Aggregate> };
            // Rejects events the aggregate doesn't have, which would never
            // match anything.
            let checks = events.iter().map(|event| {
                quote_spanned! { event.span() =>
                    let _ = <#aggregate_ty::Event as ::core::convert::From<#event>>::from;
                }
            });
            let calls = if events.is_empty() {
                quote! { .events_for::<#aggregate>(instance_id) }
            } else {
                quote! { #(.event_for::<#aggregate, #events>(instance_id))* }
            };
            (
                quote! { #aggregate_ty::Id },
                quote! { #(#checks)* ::sourcery::projection::Filters::new() #calls },
            )
        }
    };

    let predicates = where_clause.iter().flat_map(|clause| &clause.predicates);

    quote! {
        impl #impl_generics ::sourcery::Projection for #struct_name #ty_generics
        where
            #(#predicates,)*
            #struct_name #ty_generics: ::core::default::Default
        {
            const KIND: &'static str = #kind;
            type AggregateId = #aggregate_id_ty;
            type InstanceId = #instance_id_ty;
            type Metadata = #metadata_ty;

            fn init(_instance_id: &Self::InstanceId) -> Self {
                Self::default()
            }

            #[allow(unused_variables)]
            fn filters<S>(instance_id: &Self::InstanceId) -> ::sourcery::projection::Filters<S, Self>
            where
                S: ::sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
            {
                #filters
            }
        }
    }
}

/// Derives the `Reactor` trait.
///
/// The reactor receives every event of the listed types. For anything else,
/// such as only following one aggregate, implement `Reactor` manually.
///
/// # Attributes
///
/// ## Required
/// - `kind = "name"` - Reactor type identifier. Its progress is saved under
///   this name, so it must never change: under a new name, the reactor would
///   start from the first event and repeat every side effect
/// - `events(Event1, Event2, ...)` - React to these event types, using
///   `React<E>`
///
/// ## Optional
/// - `aggregate_id = Type` - Override `Reactor::AggregateId` (default:
///   `String`)
/// - `metadata = Type` - Override `Reactor::Metadata` (default: `()`)
///
/// ## On a field
/// - `instance_id` - What tells apart reactors of this type that run side by
///   side, such as the URL that each one sends events to. Each saves its own
///   progress under it. Without this, there must only be one
///
/// # Example
///
/// ```ignore
/// #[derive(Reactor)]
/// #[reactor(kind = "webhook", events(OrderPlaced))]
/// struct Webhook {
///     #[reactor(instance_id)]
///     url: String,
///     client: HttpClient,
/// }
/// ```
#[proc_macro_derive(Reactor, attributes(reactor))]
pub fn derive_reactor(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    derive_reactor_impl(&input).into()
}

/// Internal entry point that returns tokens for the reactor derive.
fn derive_reactor_impl(input: &DeriveInput) -> TokenStream2 {
    parse_or_error::<ReactorArgs, _>(input, |args| generate_reactor_impl(args, input))
}

/// Generate the reactor derive implementation tokens.
fn generate_reactor_impl(args: ReactorArgs, input: &DeriveInput) -> TokenStream2 {
    if args.events.is_empty() {
        return darling::Error::custom("events(...) must contain at least one event type")
            .with_span(&input.ident)
            .write_errors();
    }

    let name = &args.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let kind = args.kind;
    let aggregate_id_ty = type_or(args.aggregate_id, || parse_quote!(String));
    let metadata_ty = type_or(args.metadata, || parse_quote!(()));
    let events = args.events.iter();

    let fields = args
        .data
        .take_struct()
        .map_or_else(Vec::new, |fields| fields.fields);
    let mut instance_ids = fields
        .into_iter()
        .enumerate()
        .filter(|(_, field)| field.instance_id.is_present());
    let (instance_id_ty, instance_id) = match instance_ids.next() {
        Some((index, field)) => {
            let member = field.ident.map_or_else(|| index.into(), syn::Member::Named);
            (field.ty, quote!(self.#member))
        }
        None => (parse_quote!(()), quote!(())),
    };
    if let Some((_, field)) = instance_ids.next() {
        return darling::Error::custom(
            "only one field can be the instance ID: to use several, put them in a struct",
        )
        .with_span(&field.instance_id.span())
        .write_errors();
    }

    quote! {
        impl #impl_generics ::sourcery::Reactor for #name #ty_generics #where_clause {
            const KIND: &'static str = #kind;
            type AggregateId = #aggregate_id_ty;
            type Metadata = #metadata_ty;
            type InstanceId = #instance_id_ty;

            fn instance_id(&self) -> &Self::InstanceId {
                &#instance_id
            }

            fn filters<S>(_: &Self::InstanceId) -> ::sourcery::reactor::Filters<S, Self>
            where
                S: ::sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
            {
                ::sourcery::reactor::Filters::new() #(.event::<#events>())*
            }
        }
    }
}

/// Derives `DomainEvent`, which names an event.
///
/// The `kind` is required. It is saved with every event, so it must never
/// change, whereas a struct may be renamed.
///
/// # Example
///
/// ```ignore
/// #[derive(Serialize, Deserialize, DomainEvent)]
/// #[event(kind = "account.deposited")]
/// pub struct FundsDeposited {
///     amount: i64,
/// }
/// ```
#[proc_macro_derive(DomainEvent, attributes(event))]
pub fn derive_domain_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    derive_domain_event_impl(&input).into()
}

/// Internal entry point that returns tokens for the event derive.
fn derive_domain_event_impl(input: &DeriveInput) -> TokenStream2 {
    parse_or_error::<EventArgs, _>(input, |EventArgs { ident, kind }| {
        let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
        quote! {
            impl #impl_generics ::sourcery::DomainEvent for #ident #ty_generics #where_clause {
                const KIND: &'static str = #kind;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    #[test]
    /// Confirms the defaults, and that each event is registered.
    fn generate_reactor_impl_registers_every_event() {
        let compact = compact(&derive_reactor_impl(&parse_quote! {
            #[reactor(kind = "shipping", events(OrderPlaced, OrderCancelled))]
            struct Shipping;
        }));

        assert!(compact.contains("impl::sourcery::ReactorforShipping"));
        assert!(compact.contains("constKIND:&'staticstr=\"shipping\""));
        assert!(compact.contains("typeAggregateId=String;"));
        assert!(compact.contains("typeMetadata=();"));
        assert!(compact.contains("new().event::<OrderPlaced>().event::<OrderCancelled>()"));
    }

    #[test]
    /// Confirms type overrides are honored.
    fn generate_reactor_impl_respects_type_overrides() {
        let compact = compact(&derive_reactor_impl(&parse_quote! {
            #[reactor(
                kind = "shipping",
                aggregate_id = uuid::Uuid,
                metadata = RequestContext,
                events(OrderPlaced)
            )]
            struct Shipping;
        }));

        assert!(compact.contains("typeAggregateId=uuid::Uuid;"));
        assert!(compact.contains("typeMetadata=RequestContext;"));
    }

    /// Normalise token output by removing whitespace.
    fn compact(tokens: &TokenStream2) -> String {
        tokens
            .to_string()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    #[test]
    /// Verifies path parsing for `id = Type` syntax.
    fn type_path_parses_name_value_path() {
        let meta: syn::Meta = parse_quote!(id = String);
        let parsed = TypePath::from_meta(&meta).unwrap();
        assert_eq!(parsed.0, parse_quote!(String));
    }

    #[test]
    /// Ensures non-path values are rejected for `TypePath`.
    fn type_path_rejects_non_path_value() {
        let meta: syn::Meta = parse_quote!(id = "String");
        let err = TypePath::from_meta(&meta).unwrap_err();
        assert!(err.to_string().contains("expected `key = Type`"));
    }

    #[test]
    /// Confirms the kind and the default event enum name are generated.
    fn generate_aggregate_impl_uses_kind_and_default_event_enum() {
        let input: DeriveInput = parse_quote! {
            #[aggregate(kind = "account", id = String, events(FundsDeposited))]
            pub struct Account {
                balance: i64,
            }
        };

        let expanded = derive_aggregate_impl(&input);
        let compact = compact(&expanded);

        assert!(compact.contains("enumAccountEvent"));
        assert!(compact.contains("impl::sourcery::AggregateforAccount"));
        assert!(compact.contains("constKIND:&'staticstr=\"account\""));
    }

    #[test]
    /// Confirms the enum override is honored.
    fn generate_aggregate_impl_respects_event_enum_override() {
        let input: DeriveInput = parse_quote! {
            #[aggregate(
                id = String,
                events(FundsDeposited),
                kind = "bank-account",
                event_enum = "BankAccountEvent"
            )]
            pub struct Account {
                balance: i64,
            }
        };

        let expanded = derive_aggregate_impl(&input);
        let compact = compact(&expanded);

        assert!(compact.contains("enumBankAccountEvent"));
        assert!(compact.contains("constKIND:&'staticstr=\"bank-account\""));
    }

    #[test]
    /// Ensures empty event lists yield a compile-time error.
    fn generate_aggregate_impl_emits_error_on_empty_events_list() {
        let input: DeriveInput = parse_quote! {
            #[aggregate(kind = "account", id = String, events())]
            pub struct Account;
        };

        let expanded = derive_aggregate_impl(&input);
        let compact = compact(&expanded);

        assert!(compact.contains("listatleastoneeventtypeinevents(...)orcreate(...)"));
    }

    #[test]
    /// Confirms each list has its own enum, and that an event in both is one
    /// variant of the combined one.
    fn generate_aggregate_impl_separates_creation_and_update_events() {
        let compact = compact(&derive_aggregate_impl(&parse_quote! {
            #[aggregate(kind = "item", id = String, create(Listed, Restocked), events(Restocked, Sold))]
            pub struct Item;
        }));

        assert!(compact.contains("typeCreationEvent=ItemCreationEvent;"));
        assert!(compact.contains("typeUpdateEvent=ItemUpdateEvent;"));
        for (name, events) in [
            ("ItemEvent", &["Listed", "Restocked", "Sold"][..]),
            ("ItemCreationEvent", &["Listed", "Restocked"]),
            ("ItemUpdateEvent", &["Restocked", "Sold"]),
        ] {
            let body = compact.split(&format!("pubenum{name}{{")).nth(1).unwrap();
            let body = body.split('}').next().unwrap();
            for event in ["Listed", "Restocked", "Sold"] {
                let variants = body.matches(&format!("{event}({event})")).count();
                assert_eq!(variants, usize::from(events.contains(&event)), "{name}");
            }
        }
    }

    #[test]
    /// Confirms an aggregate that nothing can update has no enum for that.
    fn generate_aggregate_impl_without_events_has_no_update_enum() {
        let compact = compact(&derive_aggregate_impl(&parse_quote! {
            #[aggregate(kind = "card", id = String, create(CardIssued))]
            pub struct Card;
        }));

        assert!(compact.contains("typeCreationEvent=CardCreationEvent;"));
        assert!(compact.contains("typeUpdateEvent=!;"));
        assert_eq!(compact.matches("pubenum").count(), 2);
    }

    #[test]
    /// Confirms one enum is enough without `create(...)`.
    fn generate_aggregate_impl_without_create_uses_one_enum() {
        let compact = compact(&derive_aggregate_impl(&parse_quote! {
            #[aggregate(kind = "account", id = String, events(PointsEarned))]
            pub struct Account;
        }));

        assert!(compact.contains("typeCreationEvent=AccountEvent;"));
        assert!(compact.contains("typeUpdateEvent=AccountEvent;"));
        assert_eq!(compact.matches("pubenum").count(), 1);
    }

    #[test]
    /// Confirms the default associated types.
    fn generate_projection_impl_uses_default_types() {
        let input: DeriveInput = parse_quote! {
            #[projection(kind = "account-ledger")]
            pub struct AccountLedger;
        };

        let expanded = derive_projection_impl(&input);
        let compact = compact(&expanded);

        assert!(compact.contains("impl::sourcery::ProjectionforAccountLedger"));
        assert!(compact.contains("constKIND:&'staticstr=\"account-ledger\""));
        assert!(compact.contains("typeAggregateId=String"));
        assert!(compact.contains("typeInstanceId=()"));
        assert!(compact.contains("typeMetadata=()"));
    }

    #[test]
    /// Confirms events(...) generates a complete `Projection` impl with
    /// filters.
    fn generate_projection_impl_with_events_generates_projection_filters() {
        let input: DeriveInput = parse_quote! {
            #[projection(kind = "account-ledger", events(FundsDeposited, FundsWithdrawn))]
            pub struct AccountLedger;
        };

        let expanded = derive_projection_impl(&input);
        let compact = compact(&expanded);

        assert!(compact.contains("impl::sourcery::ProjectionforAccountLedger"));
        assert!(compact.contains("typeAggregateId=String"));
        assert!(compact.contains("typeInstanceId=()"));
        assert!(compact.contains("typeMetadata=()"));
        assert!(compact.contains("event::<FundsDeposited>()"));
        assert!(compact.contains("event::<FundsWithdrawn>()"));
    }

    #[test]
    /// Confirms projection type overrides are honored.
    fn generate_projection_impl_respects_projection_filter_type_overrides() {
        let input: DeriveInput = parse_quote! {
            #[projection(
                kind = "account-ledger",
                aggregate_id = uuid::Uuid,
                metadata = EventMetadata,
                events(FundsDeposited)
            )]
            pub struct AccountLedger;
        };

        let expanded = derive_projection_impl(&input);
        let compact = compact(&expanded);

        assert!(compact.contains("typeAggregateId=uuid::Uuid"));
        assert!(compact.contains("typeMetadata=EventMetadata"));
    }

    #[test]
    /// Confirms `aggregate = ...` filters listed events by instance.
    fn generate_projection_impl_with_aggregate_scopes_listed_events() {
        let compact = compact(&derive_projection_impl(&parse_quote! {
            #[projection(kind = "balance", aggregate = Account, events(FundsDeposited))]
            pub struct Balance;
        }));

        assert!(compact.contains("typeInstanceId=<Accountas::sourcery::Aggregate>::Id;"));
        assert!(compact.contains("new().event_for::<Account,FundsDeposited>(instance_id)}"));
    }

    #[test]
    /// Confirms `aggregate = ...` alone reads all of the aggregate's events.
    fn generate_projection_impl_with_only_aggregate_reads_all_its_events() {
        let compact = compact(&derive_projection_impl(&parse_quote! {
            #[projection(kind = "balance", aggregate = Account)]
            pub struct Balance;
        }));

        assert!(compact.contains("new().events_for::<Account>(instance_id)}"));
    }
}
