pub trait Apply<E> {
    fn apply(&mut self, event: &E);
}

pub trait Create<E>: Sized {
    fn create(event: &E) -> Self;
}

pub trait Aggregate {
    const KIND: &'static str;
    type Event;
    type Id;
    type CreationEvent: Into<Self::Event>;
    type UpdateEvent: Into<Self::Event>;

    fn from_first_event(event: &Self::CreationEvent) -> Self;

    fn apply_event(&mut self, event: &Self::UpdateEvent);
}

#[allow(dead_code)]
pub struct Created<A: Aggregate>(A::CreationEvent);

#[allow(dead_code)]
impl<A: Aggregate> Created<A> {
    pub fn new(event: impl Into<A::CreationEvent>) -> Self {
        Self(event.into())
    }
}

// Re-export at root for macro-generated code
#[allow(unused_imports)]
pub use event::{DomainEvent, DecodeError, Kind, Decode};

pub mod event {
    pub trait Kind {
        fn kind(&self) -> &'static str;
    }

    pub trait DomainEvent {
        const KIND: &'static str;
    }

    impl<T: DomainEvent> Kind for T {
        fn kind(&self) -> &'static str {
            T::KIND
        }
    }

    #[derive(Debug)]
    pub enum DecodeError<E> {
        Store(E),
        UnexpectedKind {
            kind: String,
            expected: &'static [&'static str],
        },
    }

    /// Stored event with position and metadata.
    #[derive(Clone, Debug)]
    pub struct Envelope<Id, Pos, Data, M> {
        pub aggregate_kind: String,
        pub aggregate_id: Id,
        pub kind: String,
        pub position: Pos,
        pub data: Data,
        pub metadata: M,
    }

    pub trait Store: Send + Sync {
        type Error;
        type Id;
        type Metadata;
        type Position;
        type Data: Clone + Send + Sync + 'static;

        fn decode_event<E>(
            &self,
            stored: &Envelope<Self::Id, Self::Position, Self::Data, Self::Metadata>,
        ) -> Result<E, Self::Error>
        where
            E: DomainEvent + serde::de::DeserializeOwned;
    }

    pub trait Decode: Sized {
        const KINDS: &'static [&'static str];

        fn from_stored<S: Store>(
            stored: &Envelope<S::Id, S::Position, S::Data, S::Metadata>,
            store: &S,
        ) -> Result<Self, DecodeError<S::Error>>;
    }
}

pub trait Projection: Sized {
    const KIND: &'static str;
    type AggregateId;
    type InstanceId;
    type Metadata;

    fn init(instance_id: &Self::InstanceId) -> Self;

    fn filters<S>(instance_id: &Self::InstanceId) -> Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>;
}

pub mod projection {
    #[allow(unused_imports)]
    pub use super::Filters;
}

/// Stub Filters type for trybuild tests.
pub struct Filters<S, P> {
    _s: std::marker::PhantomData<S>,
    _p: std::marker::PhantomData<P>,
}

impl<S, P> Filters<S, P>
where
    S: event::Store,
    P: Projection<AggregateId = S::Id>,
{
    pub fn new() -> Self {
        Self {
            _s: std::marker::PhantomData,
            _p: std::marker::PhantomData,
        }
    }

    pub fn event<E>(self) -> Self
    where
        E: event::DomainEvent + serde::de::DeserializeOwned,
        P: ApplyProjection<E>,
        S: event::Store<Metadata = P::Metadata>,
    {
        self
    }

    pub fn event_for<A, E>(self, _aggregate_id: &A::Id) -> Self
    where
        A: Aggregate,
        E: event::DomainEvent + serde::de::DeserializeOwned,
        P: ApplyProjection<E>,
    {
        self
    }
}

pub trait ApplyProjection<E>: Projection {
    fn apply_projection(&mut self, aggregate_id: &Self::AggregateId, event: &E, metadata: &Self::Metadata);
}

pub trait Reactor: Send + Sync + Sized + 'static {
    const KIND: &'static str;
    type AggregateId;
    type Metadata;
    type InstanceId;

    fn instance_id(&self) -> &Self::InstanceId;

    fn filters<S>(instance_id: &Self::InstanceId) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>;
}

pub trait React<E>: Reactor {}

pub mod reactor {
    /// Stub Filters type for trybuild tests.
    pub struct Filters<S, R>(std::marker::PhantomData<(S, R)>);

    impl<S: super::event::Store, R: super::Reactor> Filters<S, R> {
        pub fn new() -> Self {
            Self(std::marker::PhantomData)
        }

        pub fn event<E>(self) -> Self
        where
            E: super::DomainEvent + serde::de::DeserializeOwned,
            R: super::React<E>,
        {
            self
        }
    }
}
