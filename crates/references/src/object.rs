//! The global form: one spelling for any object either product owns.

use crate::escape;
use std::fmt;

/// The products that own objects. Their names are the global prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Product {
    Polylogue,
    Sinex,
}

impl Product {
    pub fn name(self) -> &'static str {
        match self {
            Self::Polylogue => "polylogue",
            Self::Sinex => "sinex",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Polylogue, Self::Sinex]
            .into_iter()
            .find(|product| product.name() == name)
    }
}

/// One object a product owns: its kind and its identity. What an identity
/// looks like is the owning product's; the grammar only fixes where it ends.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Object {
    product: Product,
    kind: String,
    id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ObjectError {
    #[error("`{0}` is not a global reference; write <product>:<kind>/<id>")]
    NotGlobal(String),
    #[error(
        "`{0}` is not a kind name; a kind is a lowercase letter followed by letters, digits, `-` or `_`"
    )]
    BadKind(String),
    #[error("`{0}` has no identity after its kind")]
    EmptyId(String),
    #[error(
        "`{0}` names a revision or a place; a global reference names a whole object, and an `@` or `#` in its identity is written %40 or %23"
    )]
    NotWhole(String),
    #[error("`{0}`'s escapes do not decode to UTF-8 text")]
    NotUtf8(String),
}

fn is_kind_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

impl Object {
    /// The kind must be a kind name other than a product's name; the
    /// identity must not be empty.
    pub fn new(product: Product, kind: &str, id: &str) -> Result<Self, ObjectError> {
        if !is_kind_name(kind) || Product::from_name(kind).is_some() {
            return Err(ObjectError::BadKind(kind.to_owned()));
        }
        if id.is_empty() {
            return Err(ObjectError::EmptyId(format!("{}:{kind}/", product.name())));
        }
        Ok(Self {
            product,
            kind: kind.to_owned(),
            id: id.to_owned(),
        })
    }

    /// Reads the global form. Input may qualify it as `<global form>`, with
    /// whitespace around the brackets; stored and printed text never does.
    /// Text that names a revision (`@`) or a place (`#`) is refused, since a
    /// reader that ignored it would answer for something else.
    pub fn parse(text: &str) -> Result<Self, ObjectError> {
        let not_global = || ObjectError::NotGlobal(text.to_owned());
        let global = match text.trim().strip_prefix('<') {
            Some(rest) => rest.strip_suffix('>').ok_or_else(not_global)?,
            None => text,
        };
        let (product, rest) = global.split_once(':').ok_or_else(not_global)?;
        let product = Product::from_name(product).ok_or_else(not_global)?;
        let (kind, id) = rest.split_once('/').ok_or_else(not_global)?;
        if id.contains(['@', '#']) {
            return Err(ObjectError::NotWhole(text.to_owned()));
        }
        let id =
            escape::decode(id).map_err(|escape::NotUtf8| ObjectError::NotUtf8(text.to_owned()))?;
        Self::new(product, kind, &id)
    }

    pub fn product(&self) -> Product {
        self.product
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    /// The identity, decoded.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// The global form: what is stored and sent.
impl fmt::Display for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}/", self.product.name(), self.kind)?;
        escape::write_encoded(f, &self.id, |_, c| {
            matches!(c, '%' | '@' | '#') || c.is_whitespace() || c.is_control()
        })
    }
}
