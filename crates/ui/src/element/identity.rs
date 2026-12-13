use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElementId {
    Name(&'static str),
    Value(u64),
    NamedValue(&'static str, u64),
}

impl ElementId {
    /// Matches a formatted element id (`name`, `value`, or `name:value`).
    pub fn matches_str(self, query: &str) -> bool {
        match self {
            Self::Name(name) => query == name,
            Self::Value(value) => query.parse::<u64>() == Ok(value),
            Self::NamedValue(name, value) => query
                .split_once(':')
                .is_some_and(|(q_name, q_val)| q_name == name && q_val.parse::<u64>() == Ok(value)),
        }
    }
}

impl fmt::Display for ElementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Value(value) => write!(f, "{value}"),
            Self::NamedValue(name, value) => write!(f, "{name}:{value}"),
        }
    }
}

pub trait IntoElementId {
    fn into_element_id(self) -> ElementId;
}

impl IntoElementId for &'static str {
    fn into_element_id(self) -> ElementId {
        ElementId::Name(self)
    }
}

macro_rules! impl_integer_element_id {
    ($($ty:ty),* $(,)?) => {
        $(
            impl IntoElementId for $ty {
                fn into_element_id(self) -> ElementId {
                    ElementId::Value(self as u64)
                }
            }

            impl IntoElementId for (&'static str, $ty) {
                fn into_element_id(self) -> ElementId {
                    ElementId::NamedValue(self.0, self.1 as u64)
                }
            }
        )*
    };
}

impl_integer_element_id! { u8, u16, u32, u64, usize }
