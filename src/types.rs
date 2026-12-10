#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Int,
    Bool,
    Str,
    Void,
    List(Box<Type>),
    Struct(usize),
}

impl Type {
    /// Heap (reference-counted) types.
    pub fn is_ref(&self) -> bool {
        matches!(self, Type::Str | Type::List(_) | Type::Struct(_))
    }
}
