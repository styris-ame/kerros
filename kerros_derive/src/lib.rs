use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
use quote::{ToTokens, format_ident, quote};
use syn::punctuated::Punctuated;
use syn::token::Comma;
use syn::visit_mut::VisitMut;
use syn::{
    Data, DeriveInput, Field, Fields, GenericParam, Generics, Ident, Index, Lifetime, Member, Type, parse_macro_input,
    parse_quote,
};

mod migration;
mod schema;
mod space_group;

/// Declares a group of spaces, one per field, each named after its field.
///
/// Each field takes `#[space(...)]`:
///
/// - `name = "..."` names the space something other than its field.
/// - `options = ...` sets the space's options, or their `Default` when left out.
/// - `derived_by = D` marks the space as rebuilt by the `Derivation` `D`, with no migration.
///
/// The struct takes `#[spaces(...)]`:
///
/// - `view(<cfg predicate>)` generates `{Group}Spaces`, every field by reference, and `spaces()` returning it, both
///   compiled only where the predicate holds in the deriving crate. Both are as visible as the struct, up to
///   `pub(crate)`.
///
/// # Examples
///
/// ```
/// use kerros::{Dedicated, RkyvSpace, SpaceGroup};
/// # use migrateable::{Derivation, derivation_part};
/// #
/// # #[derivation_part]
/// # fn normalize(name: &str) -> String {
/// #     name.to_lowercase()
/// # }
/// #
/// # #[derive(Derivation)]
/// # #[derivation(normalize)]
/// # struct NameIndexV1;
///
/// #[derive(SpaceGroup)]
/// #[spaces(view(test))]
/// struct ContactSpaces {
///     #[space(options = Dedicated::new(8 * 1024 * 1024))]
///     names: RkyvSpace<u32, String>,
///     #[space(name = "name_index", derived_by = NameIndexV1)]
///     by_name: RkyvSpace<String, u32>,
/// }
/// ```
#[proc_macro_derive(SpaceGroup, attributes(space, spaces))]
pub fn derive_space_group(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    space_group::derive(&input, &crate_path()).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Implements `Schema` on a struct of space groups, each field naming its group.
///
/// `#[schema(migrations = [...])]` lists the store's migrations, oldest first, checked at compile time.
/// `#[schema(after = 0x…)]`, which `migrateable prune` writes as it prunes them all, is the identity of the newest one
/// pruned, which the list starts after.
///
/// # Examples
///
/// ```
/// use kerros::{Database, DatabaseConfig, RkyvSpace, Schema, SpaceGroup};
///
/// #[derive(SpaceGroup)]
/// struct ContactSpaces {
///     names: RkyvSpace<u32, String>,
/// }
///
/// #[derive(Schema)]
/// struct Spaces {
///     contacts: ContactSpaces,
/// }
///
/// # let folder = tempfile::tempdir()?;
/// let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
/// #
/// # Ok::<_, anyhow::Error>(())
/// ```
#[proc_macro_derive(Schema, attributes(schema))]
pub fn derive_schema(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    schema::derive(&input, &crate_path()).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// `ty` as it's written, spaced the way rustfmt spaces it, like `RkyvSpace<NoteKey, [u8; 16]>`
fn type_text(ty: &Type) -> String {
    const TIGHTENED: [(&str, &str); 11] = [
        (" :: ", "::"),
        (" <", "<"),
        ("< ", "<"),
        (" >", ">"),
        (" ,", ","),
        ("[ ", "["),
        (" ]", "]"),
        (" ;", ";"),
        ("( ", "("),
        (" )", ")"),
        ("& ", "&"),
    ];
    TIGHTENED
        .into_iter()
        .fold(ty.to_token_stream().to_string(), |text, (spaced, tight)| text.replace(spaced, tight))
}

/// Declares a migration, as a struct of the spaces it touches.
///
/// Each field wraps a space, named as it was when the migration was written, in `Read`, `Change`, `Add`, `Remove`,
/// `Discard` or `Rename`. The derive generates `{Name}Old` and `{Name}New<'a>`, and implements `Migration` unless a space
/// needs a builder.
///
/// - `#[migration(group = contacts)]` on the struct names the group of its fields.
/// - `#[migration(space = "group/space")]` on a field names a space in any group.
/// - `#[migration(via = From)]` or `via = TryFrom` on a `Change` converts each value.
/// - `#[migration(to = "...")]` on a `Rename` gives the new name, in the same group or as `"group/space"`.
///
/// A migration locked by `migrateable lock` fails to compile once its declaration changes.
///
/// # Examples
///
/// ```
/// use kerros::{Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
///
/// #[derive(Migration)]
/// #[migration(group = contacts)]
/// struct WidenAges {
///     #[migration(via = From)]
///     ages: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
/// }
///
/// #[derive(SpaceGroup)]
/// struct ContactSpaces {
///     ages: RkyvSpace<u32, u64>,
/// }
///
/// #[derive(Schema)]
/// #[schema(migrations = [WidenAges])]
/// struct Spaces {
///     contacts: ContactSpaces,
/// }
///
/// # let folder = tempfile::tempdir()?;
/// let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
/// #
/// # Ok::<_, anyhow::Error>(())
/// ```
#[proc_macro_derive(Migration, attributes(migration, locked))]
pub fn derive_migration(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    migration::derive(&input, &crate_path()).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// The fields of `input`, which `derive` needs to be a struct with named fields
fn named_fields<'a>(input: &'a DeriveInput, derive: &str) -> syn::Result<&'a Punctuated<Field, Comma>> {
    match &input.data {
        Data::Struct(syn::DataStruct {
            fields: Fields::Named(fields),
            ..
        }) => Ok(&fields.named),
        _ => Err(syn::Error::new_spanned(&input.ident, format!("`{derive}` needs a struct with named fields"))),
    }
}

/// Implements `Key`, and `KeyPrefix` for the whole key. A struct also gets `KeyPrefix` for every proper leading tuple of
/// its fields, each field written from any `EncodesLike` stand-in, and for its bare first field, unless that field's
/// type is generic, a tuple or a reference, whose impls could overlap others. An enum only takes whole keys.
#[proc_macro_derive(SpaceKey)]
pub fn derive_space_key(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let kerros = crate_path();
    let ident = &input.ident;
    let generics = &input.generics;
    let (_, ty_generics, _) = generics.split_for_impl();
    let key = quote!(#ident #ty_generics);
    let fields: Vec<(Member, &Type)> = match &input.data {
        Data::Struct(data) => data.fields.iter().enumerate().map(|(index, field)| (member(field, index), &field.ty)).collect(),
        Data::Enum(_) | Data::Union(_) => Vec::new(),
    };

    let mut expanded = key_impl(&kerros, ident, generics, &fields);

    let whole_generics = with_predicates(generics, [parse_quote!(Self: #kerros::__private::storekey::Encode)]);
    let (impl_generics, _, where_clause) = whole_generics.split_for_impl();
    expanded.extend(quote! {
        impl #impl_generics #kerros::KeyPrefix<#key> for #key #where_clause {
            fn write_prefix(&self, out: &mut ::std::vec::Vec<u8>) {
                #kerros::KeyWriter::new(out).encode(self);
            }

            fn is_whole_key(&self) -> bool {
                true
            }
        }
    });

    for taken in 1..fields.len() {
        let params: Vec<Ident> = (0..taken).map(|index| format_ident!("__P{index}")).collect();
        let types: Vec<&Type> = fields[..taken].iter().map(|(_, ty)| *ty).collect();
        let indices = (0..taken).map(Index::from);
        let mut tuple_generics = generics.clone();
        tuple_generics.params.extend(
            params
                .iter()
                .zip(&types)
                .map(|(param, ty)| -> GenericParam { parse_quote!(#param: #kerros::EncodesLike<#ty>) }),
        );
        let (impl_generics, _, where_clause) = tuple_generics.split_for_impl();
        expanded.extend(quote! {
            impl #impl_generics #kerros::KeyPrefix<#key> for (#(#params,)*) #where_clause {
                fn write_prefix(&self, out: &mut ::std::vec::Vec<u8>) {
                    let mut writer = #kerros::KeyWriter::new(out);
                    #(<#params as #kerros::EncodesLike<#types>>::encode_like(&self.#indices, &mut writer);)*
                }

                fn is_whole_key(&self) -> bool {
                    false
                }
            }
        });
    }

    if let Some((_, first)) = fields.first()
        && has_bare_prefix(first, generics)
    {
        let (impl_generics, _, where_clause) = generics.split_for_impl();
        expanded.extend(quote! {
            impl #impl_generics #kerros::KeyPrefix<#key> for #first #where_clause {
                fn write_prefix(&self, out: &mut ::std::vec::Vec<u8>) {
                    #kerros::KeyWriter::new(out).encode(self);
                }

                fn is_whole_key(&self) -> bool {
                    false
                }
            }
        });
    }

    expanded.into()
}

/// `Key`, whose `leading_prefixes` hook writes each prefix through the impls above, so a test checks what they produce
fn key_impl(kerros: &TokenStream2, ident: &Ident, generics: &Generics, fields: &[(Member, &Type)]) -> TokenStream2 {
    let borrowed_args = generics.params.iter().map(|param| match param {
        GenericParam::Lifetime(_) => quote!('__de),
        GenericParam::Type(param) => param.ident.to_token_stream(),
        GenericParam::Const(param) => param.ident.to_token_stream(),
    });
    let borrowed = if generics.params.is_empty() {
        quote!(#ident)
    } else {
        quote!(#ident <#(#borrowed_args),*>)
    };

    let tuples = (1..fields.len()).map(|taken| {
        let members = fields[..taken].iter().map(|(member, _)| member);
        quote!((#(&self.#members,)*))
    });
    let bare = fields.first().filter(|(_, ty)| has_bare_prefix(ty, generics)).map(|(first, _)| quote!(&self.#first));
    let prefixes = tuples.chain(bare).chain([quote!(self)]);

    // A generic key only encodes and decodes under bounds the struct may not state, and the hook writes every field.
    // Each bound is stated for every lifetime, since one naming the key's own would also be the only way to prove it for
    // the decoded key, which borrows for another.
    let storekey = quote!(#kerros::__private::storekey);
    let has_type_params = generics.params.iter().any(|param| !matches!(param, GenericParam::Lifetime(_)));
    let bounds: Vec<syn::WherePredicate> = if has_type_params {
        let codec = parse_quote!(for<'__de> #borrowed: #storekey::Encode + #storekey::BorrowDecode<'__de>);
        let fields = fields.iter().map(|(_, ty)| {
            let ty = with_borrowed_lifetimes(ty, generics);
            parse_quote!(for<'__de> #ty: #storekey::Encode)
        });
        [codec].into_iter().chain(fields).collect()
    } else {
        Vec::new()
    };
    let key_generics = with_predicates(generics, bounds);
    let (impl_generics, ty_generics, where_clause) = key_generics.split_for_impl();

    quote! {
        impl #impl_generics #kerros::Key for #ident #ty_generics #where_clause {
            type Borrowed<'__de> = #borrowed;

            fn leading_prefixes(&self, mut f: impl FnMut(&[u8])) {
                #({
                    let mut out = ::std::vec::Vec::new();
                    #kerros::KeyPrefix::<Self>::write_prefix(&#prefixes, &mut out);
                    f(&out);
                })*
            }
        }
    }
}

/// `ty` with the key's lifetimes replaced by `'__de`, as the decoded key has it
fn with_borrowed_lifetimes(ty: &Type, generics: &Generics) -> Type {
    struct Borrowed<'g>(&'g Generics);

    impl VisitMut for Borrowed<'_> {
        fn visit_lifetime_mut(&mut self, lifetime: &mut Lifetime) {
            if self.0.lifetimes().any(|param| param.lifetime == *lifetime) {
                *lifetime = Lifetime::new("'__de", lifetime.span());
            }
        }
    }

    let mut ty = ty.clone();
    Borrowed(generics).visit_type_mut(&mut ty);
    ty
}

fn with_predicates(generics: &Generics, predicates: impl IntoIterator<Item = syn::WherePredicate>) -> Generics {
    let mut generics = generics.clone();
    generics.make_where_clause().predicates.extend(predicates);
    generics
}

fn member(field: &syn::Field, index: usize) -> Member {
    match &field.ident {
        Some(ident) => Member::Named(ident.clone()),
        None => Member::Unnamed(Index::from(index)),
    }
}

/// Whether the first field can be a prefix on its own. A generic type would make it a blanket impl, and a tuple or a
/// reference could overlap the leading tuple impls or the crate's impl for references.
fn has_bare_prefix(ty: &Type, generics: &Generics) -> bool {
    // A `macro_rules!` `$ty` arrives wrapped in an invisible group
    if let Type::Group(syn::TypeGroup {
        elem,
        ..
    })
    | Type::Paren(syn::TypeParen {
        elem,
        ..
    }) = ty
    {
        return has_bare_prefix(elem, generics);
    }
    let names: Vec<String> = generics
        .params
        .iter()
        .map(|param| match param {
            GenericParam::Lifetime(param) => param.lifetime.ident.to_string(),
            GenericParam::Type(param) => param.ident.to_string(),
            GenericParam::Const(param) => param.ident.to_string(),
        })
        .collect();
    matches!(ty, Type::Path(_) | Type::Array(_)) && !mentions(ty.to_token_stream(), &names)
}

fn mentions(tokens: TokenStream2, names: &[String]) -> bool {
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(ident) => names.iter().any(|name| ident == name),
        TokenTree::Group(group) => mentions(group.stream(), names),
        TokenTree::Punct(_) | TokenTree::Literal(_) => false,
    })
}

/// The path to kerros from the deriving crate, under the name it depends on it by. kerros names itself `kerros` too,
/// so the path works in its own code, examples and doctests alike.
fn crate_path() -> TokenStream2 {
    match proc_macro_crate::crate_name("kerros") {
        Ok(proc_macro_crate::FoundCrate::Name(name)) => {
            let ident = Ident::new(&name, Span::call_site());
            quote!(::#ident)
        }
        Ok(proc_macro_crate::FoundCrate::Itself) | Err(_) => quote!(::kerros),
    }
}
