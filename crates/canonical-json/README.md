# canonical-json

The one JSON encoding that identity hashes in Polylogue and Sinex read.

An identity hash (a message version, a document version, an event ID, a
record hash, an equivalence key) must give the same bytes for the same value
in every build of both products. serde_json does not promise that: its
`preserve_order` feature changes the order a map keeps, its
`arbitrary_precision` feature changes how a number is held, and Cargo turns a
feature on for every crate in a binary once any one crate asks for it. Each
product used to sort maps by hand at some hash sites and not at others, so a
test build and a production build could hash the same value differently.

## The encoding

`canonical_bytes(tag, &value)` returns:

1. the tag, such as `polylogue-message`, which names the kind of identity, so
   two kinds never share bytes;
2. one zero byte;
3. the value as JSON, with
   - the members of every object, at every depth, sorted by key compared as
     UTF-8 bytes; structs are objects, so their fields sort too;
   - numbers written as the value holds them (see below); an `f32` is
     written in its own shortest spelling (`0.1`), as a value and as an
     object key alike;
   - no whitespace, and strings escaped as serde_json escapes them.

An object whose members share a key, as a `#[serde(flatten)]` map holding
a struct field's name or two map keys that print alike, has no canonical
form and is refused with an error.

`canonical_hash(tag, &value)` is BLAKE3 of those bytes. Both accept any
`Serialize` value, including `serde_json::Value`; encoding a typed value and
encoding `serde_json::to_value` of it give the same bytes, except for an
`f32` in a build without `arbitrary_precision`, where the `Value` holds the
`f64` it widens to (`0.10000000149011612`). The encoder
serializes the value directly and buffers only each object's members while it
sorts them.

## Numbers in each product

How a parsed number reaches the encoder depends on serde_json's
`arbitrary_precision` feature in the product's build, and the two products
differ:

- **Polylogue** enables it. A parsed number keeps its spelling, so `1.50`
  stays `1.50` and hashes differently from `1.5`, and integers of any size
  stay exact.
- **Sinex** does not. A parsed number is held as an integer or an `f64`
  before any hash sees it, so `1.50` and `1.5` hash alike, `1e2` is written
  `100.0`, and an integer beyond `u64` becomes a float. Turning the feature
  on would change Sinex's existing hashes for numbers not written in their
  shortest form.

Typed integer and float fields are written as serde_json writes them in
both. The `canonical-json-plain` package tests the encoding as Sinex links
it; `cargo xtask check` builds it alone, since a workspace build unifies this
crate's test features into it.

`canonical_json(&value)` is the same JSON without a tag. It exists for
identities whose bytes stored records already cite: the question identity in
`query-language` and the request identity in `authored`. A new identity always
takes a tag.
