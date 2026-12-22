// Macros of other crates that give a type more than its call shows, as `macro_rules!` in a module named like the crate. Written by hand from the public documentation: only the interface.
// A file that writes the path of one, in a `use` or a call, has its calls written out by these like by a macro of its own (`rust_macros.rs`). Bodies stay empty: calls in them are no call sites.
mod bitflags {
    macro_rules! bitflags {
        ($($(#[$($about:tt)*])* $vis:vis struct $name:ident : $bits:ty { $($(#[$($of:tt)*])* const $flag:tt = $value:expr;)* })*) => {
            $(
                // The flags are no fields, but the struct reaches as far as they do.
                $(#[$($about)*])* $vis struct $name { bits: $bits, $($flag: $name,)* }
                impl $name {
                    $($(#[$($of)*])* pub const $flag: $name = $value;)*
                    pub fn empty() -> Self {}
                    pub fn all() -> Self {}
                    pub fn bits(&self) -> $bits {}
                    pub fn from_bits(bits: $bits) -> Option<Self> {}
                    pub fn from_bits_truncate(bits: $bits) -> Self {}
                    pub fn from_bits_retain(bits: $bits) -> Self {}
                    pub fn from_name(name: &str) -> Option<Self> {}
                    pub fn is_empty(&self) -> bool {}
                    pub fn is_all(&self) -> bool {}
                    pub fn intersects(&self, other: Self) -> bool {}
                    pub fn contains(&self, other: Self) -> bool {}
                    pub fn insert(&mut self, other: Self) {}
                    pub fn remove(&mut self, other: Self) {}
                    pub fn toggle(&mut self, other: Self) {}
                    pub fn set(&mut self, other: Self, value: bool) {}
                    pub fn intersection(self, other: Self) -> Self {}
                    pub fn union(self, other: Self) -> Self {}
                    pub fn difference(self, other: Self) -> Self {}
                    pub fn symmetric_difference(self, other: Self) -> Self {}
                    pub fn complement(self) -> Self {}
                    pub fn iter(&self) -> impl std::iter::Iterator<Item = Self> {}
                    pub fn iter_names(&self) -> impl std::iter::Iterator<Item = (&str, Self)> {}
                }
            )*
        };
    }
}

mod pin_project_lite {
    // `#[project = Shown]` names what `project` gives.
    macro_rules! pin_project {
        (
            $(#[$about:ident $(= $shown:ident)? $($more:tt)*])* $vis:vis $kind:ident $name:ident
            $(<$($life:lifetime $(,)?)* $($var:ident $(: $bound:ty)? $(= $default:ty)?),* $(,)?>)? $(where $($of:ty : $has:ty),* $(,)?)? $body:tt
            $($drop:item)*
        ) => {
            $(#[$about $(= $shown)? $($more)*])* $vis $kind $name $(<$($life,)* $($var $(: $bound)? $(= $default)?),*>)? $(where $($of: $has),*)? $body
            impl $(<$($life,)* $($var $(: $bound)?),*>)? $name $(<$($life,)* $($var),*>)? $(where $($of: $has),*)? {
                pub(crate) fn project(self: Pin<&mut Self>) -> PinProjection<Self> {}
                pub(crate) fn project_ref(self: Pin<&Self>) -> PinProjection<Self> {}
                pub(crate) fn project_replace(self: Pin<&mut Self>, with: Self) -> PinProjection<Self> {}
            }
            $($(type $shown = PinProjection<$name>;)?)*
            $($drop)*
        };
    }
}
