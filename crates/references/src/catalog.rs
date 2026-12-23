//! The catalog: what each product declares about its references (its kinds
//! and its provider-URL patterns), and the reference a pasted address names.

use crate::locator::{Locator, LocatorError, LocatorKind};
use crate::pattern::UrlPattern;
use crate::reference::{Product, Reference, ReferenceError, is_kind_name, parse_object};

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

    fn declares(&self, name: &str) -> bool {
        self.kinds.iter().any(|kind| kind.name == name)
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

impl Catalog {
    /// A catalog read from `home`. Each product appears at most once.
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
                !pattern
                    .output_kind()
                    .is_some_and(|kind| catalog.declares(kind))
            }) {
                return Err(CatalogError::PatternKind {
                    product,
                    output: pattern.output().to_owned(),
                });
            }
        }
        Ok(Self { home, products })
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
                        && catalog.declares(kind)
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
