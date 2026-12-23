//! The catalog: what each product declares about its references (its kinds
//! and its provider-URL patterns), and everything computed from it: input
//! normalised to the global form and the classification of what a person
//! typed or pasted.

use crate::locator::{Locator, LocatorError, LocatorKind};
use crate::pattern::UrlPattern;
use crate::reference::{
    Product, Reference, ReferenceError, Target, Written, is_kind_name, parse_object,
};
use std::fmt;

/// One kind of object a product owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kind {
    name: String,
}

impl Kind {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
        }
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What one product declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCatalog {
    product: Product,
    kinds: Vec<Kind>,
    patterns: Vec<UrlPattern>,
}

impl ProductCatalog {
    pub fn new(product: Product, kinds: Vec<Kind>) -> Self {
        Self {
            product,
            kinds,
            patterns: Vec::new(),
        }
    }

    /// Provider-URL patterns whose output uses this product's escaped object
    /// grammar (`session:chatgpt:{id}` or `result:{id}#ordinal={row}`).
    pub fn with_patterns(mut self, patterns: Vec<UrlPattern>) -> Self {
        self.patterns = patterns;
        self
    }

    pub fn product(&self) -> Product {
        self.product
    }
    pub fn kinds(&self) -> &[Kind] {
        &self.kinds
    }

    pub fn kind(&self, name: &str) -> Option<&Kind> {
        self.kinds.iter().find(|kind| kind.name == name)
    }
}

/// Every product's declarations, read from one product (`home`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    home: Product,
    products: Vec<ProductCatalog>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    #[error("{product} declares `{kind}`, which is not a kind name")]
    BadKind { product: Product, kind: String },
    #[error(
        "{product} declares `{kind}`, which is a reserved word (a locator kind or product name)"
    )]
    Reserved { product: Product, kind: String },
    #[error("{product} declares `{kind}` twice")]
    Repeated { product: Product, kind: String },
    #[error("{0} is declared twice")]
    RepeatedProduct(Product),
    #[error(
        "{product}'s URL pattern output `{output}` does not start with a kind {product} declares"
    )]
    PatternKind { product: Product, output: String },
}

/// What a person typed or pasted where a reference may stand, classified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A reference in any written form, or a URL that names one.
    Reference(Reference),
    /// A word the caller's context resolves.
    Context(ContextWord),
    /// Rows of the last list printed for this caller.
    Rows(RowPick),
    /// Anything else: a native identity or a prefix of one, which the
    /// product resolves against its data.
    Bare(String),
}

/// The words both products resolve from the caller's context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextWord {
    /// `self`: the calling session.
    CallingSession,
    /// `here`: the caller's working-directory scope (repository, worktree,
    /// project).
    Here,
    /// `last`: the product's most recent object of the kind asked for.
    Last,
    /// `latest`: the same as `last` in every product today; kept as a word
    /// because both products accept it.
    Latest,
}

impl ContextWord {
    pub fn word(self) -> &'static str {
        match self {
            Self::CallingSession => "self",
            Self::Here => "here",
            Self::Last => "last",
            Self::Latest => "latest",
        }
    }
    pub(crate) fn from_word(word: &str) -> Option<Self> {
        [Self::CallingSession, Self::Here, Self::Last, Self::Latest]
            .into_iter()
            .find(|candidate| candidate.word() == word)
    }
}

/// `@…`: rows of the last list printed in this terminal or session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowPick {
    /// `@last`: the last answer printed here.
    LastAnswer,
    /// `@*`: every row of the last list as printed.
    All,
    /// `@3`, `@3.2`, `@2-5`, `@1,4`: the listed rows, in the order written.
    Rows(Vec<RowSpan>),
}

/// One item of a row pick. Rows and hits count from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowSpan {
    /// `@3`
    Row(u64),
    /// `@3.2`: hit 2 of row 3.
    Hit { row: u64, hit: u64 },
    /// `@2-5`: rows 2 to 5, both included.
    Range { first: u64, last: u64 },
}

impl fmt::Display for RowPick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LastAnswer => f.write_str("@last"),
            Self::All => f.write_str("@*"),
            Self::Rows(spans) => {
                let spans: Vec<String> = spans
                    .iter()
                    .map(|span| match span {
                        RowSpan::Row(row) => row.to_string(),
                        RowSpan::Hit { row, hit } => format!("{row}.{hit}"),
                        RowSpan::Range { first, last } => format!("{first}-{last}"),
                    })
                    .collect();
                write!(f, "@{}", spans.join(","))
            }
        }
    }
}

impl RowPick {
    /// Parses `@last`, `@*` or a comma-separated list of `N`, `N.M` and
    /// `N-M`, all counting from 1.
    pub fn parse(text: &str) -> Option<Self> {
        let body = text.strip_prefix('@')?;
        match body {
            "last" => return Some(Self::LastAnswer),
            "*" => return Some(Self::All),
            _ => {}
        }
        let number = |text: &str| -> Option<u64> {
            (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse().ok())
                .flatten()
                .filter(|&n| n > 0)
        };
        let spans = body
            .split(',')
            .map(|item| {
                if let Some((row, hit)) = item.split_once('.') {
                    Some(RowSpan::Hit {
                        row: number(row)?,
                        hit: number(hit)?,
                    })
                } else if let Some((first, last)) = item.split_once('-') {
                    let (first, last) = (number(first)?, number(last)?);
                    (first <= last).then_some(RowSpan::Range { first, last })
                } else {
                    Some(RowSpan::Row(number(item)?))
                }
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self::Rows(spans))
    }
}

impl Catalog {
    /// A catalog read from `home`. Each product appears at most once; a
    /// product that is absent is not checked: its kinds are accepted as written.
    pub fn new(home: Product, products: Vec<ProductCatalog>) -> Result<Self, CatalogError> {
        for (index, catalog) in products.iter().enumerate() {
            let product = catalog.product;
            if products[..index]
                .iter()
                .any(|other| other.product == product)
            {
                return Err(CatalogError::RepeatedProduct(product));
            }
            for (index_of_kind, kind) in catalog.kinds.iter().enumerate() {
                let name = kind.name.clone();
                if !is_kind_name(&name) {
                    return Err(CatalogError::BadKind {
                        product,
                        kind: name,
                    });
                }
                if LocatorKind::from_name(&name).is_some() || Product::from_name(&name).is_some() {
                    return Err(CatalogError::Reserved {
                        product,
                        kind: name,
                    });
                }
                if catalog.kinds[..index_of_kind]
                    .iter()
                    .any(|other| other.name == name)
                {
                    return Err(CatalogError::Repeated {
                        product,
                        kind: name,
                    });
                }
            }
            if let Some(pattern) = catalog.patterns.iter().find(|pattern| {
                pattern
                    .output_kind()
                    .and_then(|kind| catalog.kind(kind))
                    .is_none()
            }) {
                return Err(CatalogError::PatternKind {
                    product,
                    output: pattern.output().to_owned(),
                });
            }
        }
        Ok(Self { home, products })
    }

    pub fn home(&self) -> Product {
        self.home
    }

    pub fn product(&self, product: Product) -> Option<&ProductCatalog> {
        self.products
            .iter()
            .find(|catalog| catalog.product == product)
    }

    /// Parses a reference written in any form: global, local to `home`, or a
    /// locator. The result is the global reference. A local form whose kind
    /// `home` does not declare is refused, with the global form when the
    /// other product declares it.
    pub fn parse(&self, text: &str) -> Result<Reference, ReferenceError> {
        match Written::split(text)? {
            Written::Global { product, rest } => {
                let (kind, tail) =
                    rest.split_once('/')
                        .ok_or_else(|| ReferenceError::NoKindAfterProduct {
                            text: text.to_owned(),
                            product,
                        })?;
                self.check_kind(product, kind)?;
                parse_object(text, product, kind, tail)
            }
            Written::Locator { text } => Ok(Reference::locator(Locator::parse(text)?)),
            Written::Local { kind, rest } => {
                if let Some(home) = self.product(self.home)
                    && home.kind(kind).is_none()
                {
                    let owner = self.products.iter().find(|catalog| {
                        catalog.product != self.home && catalog.kind(kind).is_some()
                    });
                    return Err(match owner {
                        Some(owner) => ReferenceError::OtherProductKind {
                            kind: kind.to_owned(),
                            home: self.home,
                            owner: owner.product,
                            suggestion: format!("{}:{kind}/{rest}", owner.product),
                        },
                        None => ReferenceError::UnknownKind {
                            product: self.home,
                            kind: kind.to_owned(),
                        },
                    });
                }
                parse_object(text, self.home, kind, rest)
            }
        }
    }

    fn check_kind(&self, product: Product, kind: &str) -> Result<(), ReferenceError> {
        match self.product(product) {
            Some(catalog) if catalog.kind(kind).is_none() => Err(ReferenceError::UnknownKind {
                product,
                kind: kind.to_owned(),
            }),
            _ => Ok(()),
        }
    }

    /// Print local forms using the same declarations that parse them.
    pub fn written(&self, reference: &Reference) -> String {
        match reference.target() {
            Target::Locator(locator)
                if self.home == Product::Polylogue && locator.kind() == LocatorKind::File =>
            {
                format!("<{}>", reference.global())
            }
            Target::Object(object) if object.product() == self.home => {
                let mut text = format!("{}:{}", object.kind(), object.written_tail());
                if let Some(selector) = reference.selector() {
                    text.push('#');
                    text.push_str(&selector.to_string());
                }
                text
            }
            _ => reference.global(),
        }
    }

    /// Classifies input where a reference may stand: a context word, a row
    /// pick, a URL (a product's provider URL, a catalog URL, or any other URL
    /// as a `url:` locator), a reference in any written form, or bare text for
    /// the product to resolve.
    pub fn read_input(&self, text: &str) -> Result<Input, ReferenceError> {
        let text = text.trim();
        if text.starts_with('<') {
            return self.parse(text).map(Input::Reference);
        }
        if let Some(word) = ContextWord::from_word(text) {
            return Ok(Input::Context(word));
        }
        if text.starts_with('@') {
            return RowPick::parse(text)
                .map(Input::Rows)
                .ok_or_else(|| ReferenceError::BadRowPick(text.to_owned()));
        }
        let head = text.split_once(':').map(|(head, _)| head);
        let known_head = head.is_some_and(|head| {
            Product::from_name(head).is_some()
                || LocatorKind::from_name(head).is_some()
                || self
                    .products
                    .iter()
                    .any(|catalog| catalog.kind(head).is_some())
        });
        if known_head {
            return self.parse(text).map(Input::Reference);
        }
        if text.contains("://") {
            return self.read_url(text).map(Input::Reference);
        }
        Ok(Input::Bare(text.to_owned()))
    }

    /// A pasted address as a reference: the products' provider-URL patterns
    /// (home first), then the shared canonicalizer.
    pub fn read_url(&self, text: &str) -> Result<Reference, ReferenceError> {
        let located = Locator::from_url(text)?;
        if located.locator.kind() == LocatorKind::Url {
            let url = url::Url::parse(located.locator.value()).map_err(|error| {
                LocatorError::NotAbsoluteUrl {
                    text: text.to_owned(),
                    reason: error.to_string(),
                }
            })?;
            let home_first = self
                .products
                .iter()
                .filter(|catalog| catalog.product == self.home)
                .chain(
                    self.products
                        .iter()
                        .filter(|catalog| catalog.product != self.home),
                );
            // Literal native identifiers keep their URL spelling, before the
            // locator canonicalizer decodes unreserved escapes or changes case.
            let original = url::Url::parse(text).map_err(|error| LocatorError::NotAbsoluteUrl {
                text: text.to_owned(),
                reason: error.to_string(),
            })?;
            for catalog in home_first {
                for pattern in &catalog.patterns {
                    let matched_url = if pattern.has_literal_captures() {
                        &original
                    } else {
                        &url
                    };
                    if let Some(written) = pattern.apply(matched_url)
                        && let Some((kind, rest)) = written.split_once(':')
                        && catalog.kind(kind).is_some()
                        && let Ok(reference) = parse_object(&written, catalog.product, kind, rest)
                    {
                        let selector = match (reference.selector(), located.selector.as_ref()) {
                            (Some(pattern), Some(fragment)) => {
                                Some(pattern.clone().merge(fragment.clone())?)
                            }
                            (Some(pattern), None) => Some(pattern.clone()),
                            (None, fragment) => fragment.cloned(),
                        };
                        return Ok(reference.with_selector(selector));
                    }
                }
            }
        }
        Ok(Reference::locator(located))
    }
}
