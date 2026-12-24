# references

How Polylogue and Sinex write what they refer to: the global form that names
an object of either product, and the codec for a product's own stored forms.
What an identity means stays the product's; this crate fixes where each part
of a reference begins and ends and how it is written.

## The global form

`<product>:<kind>/<id>`, for example `sinex:ev/0190a1b2`. `Object` holds one,
`Object::parse` reads it and `Display` writes it. It is what is stored and
sent between the products, and it names one whole object.

- **Product** is `polylogue` or `sinex`.
- **Kind** is a lowercase letter followed by lowercase letters, digits, `-`
  or `_`, and is not a product's name. The products declare their kinds; the
  form reads a kind nobody has declared here.
- **Identity** is the rest. It may hold `:` and `/`
  (`sinex:record/<material>/<offset>/<type>`). `@`, `#`, `%`, whitespace and
  control characters inside it are percent-encoded.
- **No revision and no place.** Text with a plain `@` or `#` in its identity
  is refused as `ObjectError::NotWhole`, so a reader never answers for the
  whole object when a part was asked for.
- **Local text is refused**, since it does not name its product.

A `%` that does not start an escape is a literal `%`; printing encodes it as
`%25`, so nothing is refused for holding a `%`.

`<global form>` is an input qualification. Whitespace outside the brackets
is ignored; the inner text keeps its ordinary escaping rules, and nothing
else is read inside it. Stored and printed text never has the brackets.

## Stored local addresses

Products with existing stored local references can declare a
`references::local::Form` and map its parsed parts to their typed IDs. These
forms preserve literal identities, ranges, member ordinals, opaque keys,
revisions and parts, invocations and spans. They escape a delimiter only
where it has meaning for that part, and a percent sign only where it would
start an escape. The same codec writes the parts back in that stored
spelling. In Polylogue, a literal URL keeps its original address and a
Git path keeps its commit key. The model validates run UUIDs, origins and
which addresses can contain text.

The query language also has its own quoted literals. A saved query source
binds typed arguments and a result source selects rows or matches. For
example, `result:"source.matches".matches` selects the match population
of the result with the literal ID `source.matches`.
