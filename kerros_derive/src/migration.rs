use std::collections::{BTreeMap, HashMap};

use migrateable_lock::{After, Hasher, Item, Kind, Lock};
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Error, Field, GenericArgument, Ident, LitStr, PathArguments, Result, Token, Type, Visibility};

use crate::{named_fields, type_text};

/// What happens to a field's space, as its type's wrapper says
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wrapper {
    Read,
    Change,
    Add,
    Remove,
    Discard,
    Rename,
}

impl Wrapper {
    const ALL: [Wrapper; 6] = [Self::Read, Self::Change, Self::Add, Self::Remove, Self::Discard, Self::Rename];

    fn name(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Change => "Change",
            Self::Add => "Add",
            Self::Remove => "Remove",
            Self::Discard => "Discard",
            Self::Rename => "Rename",
        }
    }
}

/// `#[migration(via = …)]` on a `Change`
#[derive(Clone, Copy, PartialEq, Eq)]
enum Via {
    None,
    From,
    TryFrom,
}

impl Via {
    fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::From => "From",
            Self::TryFrom => "TryFrom",
        }
    }
}

/// A field of a migration: a space, and what happens to it
struct Op<'a> {
    ident: &'a Ident,
    vis: &'a Visibility,
    /// The field's type, its wrapper with the spaces in it
    ty: &'a Type,
    wrapper: Wrapper,
    /// The space before the migration, which every op but an `Add` has
    old: Option<&'a Type>,
    /// The space after a `Change` or an `Add`
    new: Option<&'a Type>,
    /// The space's full name
    space: String,
    /// A `Rename`'s new full name, which one that only renames variants leaves out
    to: Option<String>,
    /// The held blob variants a `Rename` gives new names, each `(old, new)`, by old name
    variants: Vec<(String, String)>,
    /// Where `variants` is given, which is where a space without variants is reported
    variants_span: Span,
    via: Via,
    /// Where `via` is given, which is where a conversion that doesn't exist is reported
    via_span: Span,
}

impl Op<'_> {
    /// Whether the app writes a builder for it
    fn builds(&self) -> bool {
        self.wrapper == Wrapper::Add || self.wrapper == Wrapper::Change && self.via == Via::None
    }

    fn name(&self) -> String {
        self.ident.unraw().to_string()
    }
}

pub(crate) fn derive(input: &DeriveInput, kerros: &TokenStream) -> Result<TokenStream> {
    if let Some(param) = input.generics.params.first() {
        return Err(Error::new_spanned(param, "a migration can't be generic, since its declaration is one fixed set of types"));
    }
    let fields = named_fields(input, "Migration")?;
    let ident = &input.ident;
    let name = ident.unraw().to_string();
    if fields.is_empty() {
        return Err(Error::new_spanned(ident, format!("`{name}` declares no spaces, so it changes nothing")));
    }
    let group = group(input)?;
    let ops = fields.iter().map(|field| op(field, group.as_deref())).collect::<Result<Vec<_>>>()?;
    let Some(ops) = ops.into_iter().collect::<Option<Vec<_>>>() else {
        return Ok(TokenStream::new());
    };
    check_names(&ops)?;
    if !ops.iter().any(Op::builds)
        && let Some(removed) = ops.iter().find(|op| op.wrapper == Wrapper::Remove)
    {
        let message =
            format!("`{name}` removes `{}`, but builds nothing that could read its rows. Use `Discard`.", removed.space);
        return Err(Error::new_spanned(removed.ident, message));
    }
    let lock = migrateable_lock::read(
        Kind::Migration,
        input.attrs.iter().filter(|attr| attr.path().is_ident("locked")).map(|attr| attr.meta.to_token_stream()),
    )
    .map_err(|error| Error::new(error.span, error.message))?;

    let vis = &input.vis;
    let old_ident = format_ident!("{name}Old", span = ident.span());
    let old_fields = ops.iter().filter_map(|op| {
        let Op {
            ident,
            vis,
            ..
        } = op;
        let space = op.old?;
        let frozen = match op.wrapper {
            Wrapper::Discard => quote!(<#space as #kerros::__private::Discarded>::Frozen),
            Wrapper::Rename => quote!(<#space as #kerros::RenameSpace>::Frozen),
            _ => quote!(#kerros::Frozen<#space>),
        };
        Some(quote!(#vis #ident: #frozen))
    });
    let builders: Vec<TokenStream> = ops
        .iter()
        .filter(|op| op.builds())
        .map(|op| {
            let Op {
                ident,
                vis,
                ..
            } = op;
            let space = op.new.expect("a builder builds the new space");
            quote!(#vis #ident: #kerros::Build<'a, <#space as #kerros::ReadSpace>::Key, <#space as #kerros::BuildSpace>::Owned>)
        })
        .collect();
    // `New` is a struct of the builders, or with none to write, `()` and a `build` that returns it
    let (new, new_item) = if builders.is_empty() {
        let build = quote! {
            impl #kerros::Migration for #ident {
                fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {}
            }
        };
        (quote!(()), build)
    } else {
        let new_ident = format_ident!("{name}New", span = ident.span());
        let doc = format!("What [`{name}`] builds: a builder for each space it adds, and each it changes without `via`");
        let new_struct = quote! {
            #[doc = #doc]
            #[allow(dead_code, reason = "only the engine reads the builders")]
            #vis struct #new_ident<'a> {
                #(#builders,)*
            }
        };
        (quote!(#new_ident<'a>), new_struct)
    };

    let (declaration, hash) = declaration(&name, group.as_deref(), &ops, lock.as_ref(), kerros);
    let engine = engine(ident, &old_ident, &ops, kerros);
    let checks = checks(ident, &ops, kerros);
    let item = Item {
        kind: Kind::Migration,
        name: &name,
        start: item_start(input),
        current: quote!(<#ident as #kerros::MigrationSpaces>::DECLARATION.hash),
    };
    let lock_check = migrateable_lock::check(&quote!(#kerros::__private::migrateable), &item, lock.as_ref());
    let old_doc = format!("The spaces [`{name}`] reads, frozen for the whole migration");
    Ok(quote! {
        #[doc = #old_doc]
        #[allow(dead_code, reason = "a migration needn't read every space it declares")]
        #vis struct #old_ident {
            #(#old_fields,)*
        }

        #new_item

        impl #kerros::__private::DerivedMigration for #ident {}

        impl #kerros::__private::DeclarationHash for #ident {
            const DECLARATION_HASH: u128 = #hash;
        }

        impl #kerros::MigrationSpaces for #ident {
            const DECLARATION: #kerros::MigrationDecl = #declaration;
            type Old = #old_ident;
            type New<'a> = #new;
        }

        #engine
        #checks
        #lock_check
    })
}

/// `#[migration(group = …)]`, the group the fields' names are in
fn group(input: &DeriveInput) -> Result<Option<String>> {
    let mut group = None;
    for attr in input.attrs.iter().filter(|attr| attr.path().is_ident("migration")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("group") {
                return Err(meta.error("expected `group`"));
            }
            let name = meta.value()?.call(Ident::parse_any)?;
            if group.replace(name.unraw().to_string()).is_some() {
                return Err(meta.error("`group` is given twice"));
            }
            Ok(())
        })?;
    }
    Ok(group)
}

/// The field as an op, or `None` when its wrapper is given the wrong number of spaces, which rustc reports itself
fn op<'a>(field: &'a Field, group: Option<&str>) -> Result<Option<Op<'a>>> {
    let ident = field.ident.as_ref().expect("the fields are named");
    let (wrapper, spaces) = wrapper(&field.ty)?;
    let mut via: Option<Ident> = None;
    let mut to: Option<LitStr> = None;
    let mut space: Option<LitStr> = None;
    let mut variants: Option<(Span, Vec<VariantRename>)> = None;
    for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("migration")) {
        attr.parse_nested_meta(|meta| {
            let key = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
            let taken = match key.as_str() {
                "via" => via.replace(meta.value()?.parse()?).is_some(),
                "to" => to.replace(meta.value()?.parse()?).is_some(),
                "space" => space.replace(meta.value()?.parse()?).is_some(),
                "variants" => {
                    let content;
                    syn::parenthesized!(content in meta.input);
                    let renames = Punctuated::<VariantRename, Token![,]>::parse_terminated(&content)?;
                    variants.replace((meta.path.span(), renames.into_iter().collect())).is_some()
                }
                _ => return Err(meta.error("expected `via`, `to`, `space` or `variants`")),
            };
            if taken {
                return Err(meta.error(format!("`{key}` is given twice")));
            }
            Ok(())
        })?;
    }

    let via_span = via.as_ref().map_or_else(|| field.ty.span(), Ident::span);
    let via = match via {
        None => Via::None,
        Some(via) if wrapper != Wrapper::Change => {
            return Err(Error::new_spanned(via, "only a `Change` takes `via`, which converts each of its values"));
        }
        Some(via) if via == "From" => Via::From,
        Some(via) if via == "TryFrom" => Via::TryFrom,
        Some(via) => return Err(Error::new_spanned(via, "`via` is `From` or `TryFrom`")),
    };
    let space = match space {
        Some(space) => full_name(&space)?,
        None => {
            let Some(group) = group else {
                return Err(Error::new_spanned(
                    ident,
                    format!(
                        "`{}` names a space in the migration's group, but it has none. Give the migration \
                         `#[migration(group = …)]`, or the field a full name with `#[migration(space = \"group/name\")]`.",
                        ident.unraw()
                    ),
                ));
            };
            format!("{group}/{}", ident.unraw())
        }
    };
    let variants_span = variants.as_ref().map_or_else(|| field.ty.span(), |(span, _)| *span);
    let variants = match variants {
        None => Vec::new(),
        Some((span, _)) if wrapper != Wrapper::Rename => {
            return Err(Error::new(span, "only a `Rename` takes `variants`, which renames a held blob space's variants"));
        }
        Some((span, renames)) => variant_renames(span, renames)?,
    };
    let to = match (wrapper, to) {
        (Wrapper::Rename, Some(to)) if to.value().contains('/') => Some(full_name(&to)?),
        (Wrapper::Rename, Some(to)) => {
            let name = to.value();
            if name.is_empty() || name.contains('.') {
                return Err(Error::new(to.span(), "a space name can't be empty or hold a '.'"));
            }
            let Some(group) = group else {
                let message = "this names a space in the migration's group, but it has none. Give the full name, `group/name`.";
                return Err(Error::new(to.span(), message));
            };
            Some(format!("{group}/{name}"))
        }
        (Wrapper::Rename, None) if !variants.is_empty() => None,
        (Wrapper::Rename, None) => {
            let message = "a `Rename` needs the space's new name, `#[migration(to = \"…\")]`, or new names for its \
                           variants, `#[migration(variants(\"old\" = \"new\"))]`";
            return Err(Error::new_spanned(ident, message));
        }
        (_, Some(to)) => return Err(Error::new(to.span(), "only a `Rename` takes `to`")),
        (_, None) => None,
    };
    let (old, new) = match (wrapper, &spaces[..]) {
        (Wrapper::Change, [old, new]) => (Some(*old), Some(*new)),
        (Wrapper::Change, _) => return Ok(None),
        (Wrapper::Add, [space]) => (None, Some(*space)),
        (_, [space]) => (Some(*space), None),
        _ => return Ok(None),
    };
    Ok(Some(Op {
        ident,
        vis: &field.vis,
        ty: &field.ty,
        wrapper,
        old,
        new,
        space,
        to,
        variants,
        variants_span,
        via,
        via_span,
    }))
}

/// One `"old" = "new"` of `#[migration(variants(…))]`
struct VariantRename {
    old: LitStr,
    new: LitStr,
}

impl Parse for VariantRename {
    fn parse(input: ParseStream) -> Result<Self> {
        let old = input.parse()?;
        input.parse::<Token![=]>()?;
        Ok(Self {
            old,
            new: input.parse()?,
        })
    }
}

/// The variant renames given at `span`, checked, by old name: at least one, every name a variant can have, and no
/// variant renamed twice, to the name it has, or to a name another is renamed to
fn variant_renames(span: Span, renames: Vec<VariantRename>) -> Result<Vec<(String, String)>> {
    if renames.is_empty() {
        return Err(Error::new(span, "`variants` renames at least one variant: `variants(\"old\" = \"new\")`"));
    }
    // By old name, which is the order they're declared and hashed in
    let mut olds = BTreeMap::new();
    let mut news = HashMap::new();
    for VariantRename {
        old,
        new,
    } in renames
    {
        for name in [&old, &new] {
            let value = name.value();
            if value.is_empty() || value.contains(['/', '.']) {
                return Err(Error::new(name.span(), "a variant name can't be empty or hold a '/' or a '.'"));
            }
        }
        let (old_name, new_name) = (old.value(), new.value());
        if old_name == new_name {
            return Err(Error::new(new.span(), format!("the variant `{old_name}` is renamed to the name it has")));
        }
        if olds.insert(old_name.clone(), new_name.clone()).is_some() {
            return Err(Error::new(old.span(), format!("the variant `{old_name}` is renamed twice")));
        }
        if let Some(other) = news.insert(new_name.clone(), old_name) {
            return Err(Error::new(new.span(), format!("`{other}` is renamed to `{new_name}` too")));
        }
    }
    Ok(olds.into_iter().collect())
}

/// A field's wrapper, and the spaces it wraps: none when it's given anything but types
fn wrapper(ty: &Type) -> Result<(Wrapper, Vec<&Type>)> {
    const HELP: &str = "a migration's field is its space wrapped in what happens to it: `Read<S>`, `Change<Old, New>`, \
                        `Add<S>`, `Remove<S>`, `Discard<S>` or `Rename<S>`";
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
        return wrapper(elem);
    }
    let Type::Path(syn::TypePath {
        qself: None,
        path,
    }) = ty
    else {
        return Err(Error::new_spanned(ty, HELP));
    };
    let segment = path.segments.last().ok_or_else(|| Error::new_spanned(ty, HELP))?;
    let wrapper = Wrapper::ALL
        .into_iter()
        .find(|wrapper| segment.ident == wrapper.name())
        .ok_or_else(|| Error::new_spanned(ty, HELP))?;
    let spaces = match &segment.arguments {
        PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .map(|arg| match arg {
                GenericArgument::Type(space) => Some(space),
                _ => None,
            })
            .collect::<Option<_>>()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    Ok((wrapper, spaces))
}

/// A full space name as given, `group/name`
fn full_name(name: &LitStr) -> Result<String> {
    let value = name.value();
    match value.split_once('/') {
        Some((group, space)) if [group, space].iter().all(|part| !part.is_empty() && !part.contains(['/', '.'])) => Ok(value),
        _ => Err(Error::new(
            name.span(),
            "a full space name is `group/name`, neither of which can be empty or hold a '/' or a '.'",
        )),
    }
}

/// Every space is named once, and nothing is renamed onto another field's space
fn check_names(ops: &[Op<'_>]) -> Result<()> {
    let mut names: HashMap<&str, &Op> = HashMap::new();
    for op in ops {
        if let Some(other) = names.insert(&op.space, op) {
            let message =
                format!("`{}` and `{}` both name `{}`, but a migration names a space once", other.name(), op.name(), op.space);
            return Err(Error::new_spanned(op.ident, message));
        }
    }
    for op in ops {
        let Some(to) = &op.to else {
            continue;
        };
        if *to == op.space {
            return Err(Error::new_spanned(op.ident, format!("`{}` is renamed to the name it has", op.name())));
        }
        if let Some(other) = names.insert(to, op) {
            let message = format!("`{}` is renamed to `{to}`, which `{}` names too", op.name(), other.name());
            return Err(Error::new_spanned(op.ident, message));
        }
    }
    Ok(())
}

/// The `MigrationDecl`, and its hash. The hash folds each op's kind, space, `to`, `via` and variants, which are known
/// now and hashed here, with its types' hashes, which only exist once they're compiled and are folded in `const`. The ops
/// go in order of their spaces' names, so the order of the fields doesn't count. The declaration reads its hash from the
/// migration's `DeclarationHash`, which the lock leaves out, so a lock can name the hash without a cycle.
fn declaration(
    name: &str,
    group: Option<&str>,
    ops: &[Op<'_>],
    lock: Option<&Lock>,
    kerros: &TokenStream,
) -> (TokenStream, TokenStream) {
    let mut sorted: Vec<&Op> = ops.iter().collect();
    sorted.sort_by(|a, b| a.space.cmp(&b.space));

    let mut hasher = Hasher::new();
    hasher.number(sorted.len());
    let mut type_hashes = Vec::new();
    let decls = sorted.iter().map(|op| {
        hasher.str(op.wrapper.name());
        hasher.str(&op.space);
        // Names are never empty, so no `to` hashes apart from every `to`
        hasher.str(op.to.as_deref().unwrap_or_default());
        hasher.str(op.via.name());
        // Only an op that renames variants hashes them, so every other keeps the hash it had before they could be
        if !op.variants.is_empty() {
            hasher.str("variants");
            hasher.number(op.variants.len());
            for (old, new) in &op.variants {
                hasher.str(old);
                hasher.str(new);
            }
        }
        type_hashes.extend(op.old.iter().chain(&op.new).map(|space| space_hash(space, kerros)));

        let type_decl = |space: Option<&Type>| match space {
            Some(space) => {
                let hash = space_hash(space, kerros);
                let text = type_text(space);
                quote!(::core::option::Option::Some(#kerros::TypeDecl {
                    hash: #hash,
                    type_text: #text,
                }))
            }
            None => quote!(::core::option::Option::None),
        };
        let kind = format_ident!("{}", op.wrapper.name());
        let space = &op.space;
        let old_type = type_decl(op.old);
        let new_type = type_decl(op.new);
        let to = match &op.to {
            Some(to) => quote!(::core::option::Option::Some(#to)),
            None => quote!(::core::option::Option::None),
        };
        let via = format_ident!("{}", op.via.name());
        let field = op.name();
        let variants = op.variants.iter().map(|(old, new)| quote!((#old, #new)));
        quote! {
            #kerros::OpDecl {
                kind: #kerros::OpKind::#kind,
                field: #field,
                space: #space,
                old_type: #old_type,
                new_type: #new_type,
                to: #to,
                via: #kerros::Via::#via,
                variants: &[#(#variants,)*],
            }
        }
    });
    let decls: Vec<TokenStream> = decls.collect();
    let structure = hasher.finish();

    let group = match group {
        Some(group) => quote!(::core::option::Option::Some(#group)),
        None => quote!(::core::option::Option::None),
    };
    let migrateable = quote!(#kerros::__private::migrateable);
    let lock = match lock {
        None => quote!(#kerros::Lock::Unlocked),
        Some(lock) => {
            let hash = lock.hash.tokens(&migrateable);
            let after = match &lock.after {
                Some(After::Identity(after)) => {
                    let after = after.tokens(&migrateable);
                    quote!(::core::option::Option::Some(#after))
                }
                _ => quote!(::core::option::Option::None),
            };
            quote!(#kerros::Lock::Locked { hash: #hash, after: #after })
        }
    };
    let declaration = quote! {
        #kerros::MigrationDecl {
            name: #name,
            path: ::core::concat!(::core::module_path!(), "::", #name),
            group: #group,
            ops: &[#(#decls,)*],
            hash: <Self as #kerros::__private::DeclarationHash>::DECLARATION_HASH,
            lock: #lock,
        }
    };
    (declaration, quote!(#migrateable::fold_hashes(#structure, &[#(#type_hashes,)*])))
}

/// How the engine makes `Old` from the store, and takes every space the migration builds: each builder of `New`, and
/// each `via` conversion
fn engine(ident: &Ident, old_ident: &Ident, ops: &[Op<'_>], kerros: &TokenStream) -> TokenStream {
    let private = quote!(#kerros::__private);
    // The parameters keep the derive's own span where the field's span is given, since a field a macro's caller wrote
    // has the caller's hygiene, which can't see them
    let (spaces, old) = (quote!(spaces), quote!(old));
    // On the space, so one a migration can't read is reported there
    let frozen = ops.iter().filter_map(|op| {
        let (field, space) = (op.ident, &op.space);
        Some(quote_spanned!(op.old?.span()=> #field: <_ as #private::Freeze>::freeze(#spaces, #space)))
    });
    let targets = ops.iter().filter_map(|op| {
        let (field, space) = (op.ident, &op.space);
        let new = op.new?;
        // All of it on `via`, path included, so a conversion that doesn't exist is reported there even when the
        // compiler blames the whole call, as it does for a missing `TryFrom` it looked for through `From`
        let at_via = respanned(&private, op.via_span);
        let build = match (op.via, op.old) {
            (Via::From, Some(old_space)) => {
                quote_spanned!(op.via_span=> #at_via::via_from::<#old_space, #new>(&#old.#field))
            }
            (Via::TryFrom, Some(old_space)) => {
                quote_spanned!(op.via_span=> #at_via::via_try_from::<#old_space, #new>(&#old.#field))
            }
            _ => quote!(new.#field),
        };
        Some(quote!(#private::target::<#new>(#space, #build)))
    });
    quote! {
        impl #private::MigrationTargets for #ident {
            fn freeze(#spaces: &#private::OldSpaces) -> Self::Old {
                #old_ident {
                    #(#frozen,)*
                }
            }

            #[allow(unused_variables, reason = "a migration needn't build anything")]
            fn targets<'a>(#old: &'a Self::Old, new: Self::New<'a>) -> ::std::vec::Vec<#private::Target<'a>> {
                ::std::vec![#(#targets,)*]
            }
        }
    }
}

/// `tokens` with every token at `span`
fn respanned(tokens: &TokenStream, span: Span) -> TokenStream {
    tokens
        .clone()
        .into_iter()
        .map(|mut token| {
            token.set_span(span);
            token
        })
        .collect()
}

fn space_hash(space: &Type, kerros: &TokenStream) -> TokenStream {
    quote_spanned!(space.span()=> <#space as #kerros::SpaceType>::HASH)
}

/// Reads every field, since a migration struct is only ever declared and the compiler would otherwise warn they're
/// never read
fn checks(ident: &Ident, ops: &[Op<'_>], kerros: &TokenStream) -> TokenStream {
    let fields: Vec<&Ident> = ops.iter().map(|op| op.ident).collect();
    let wrappers = ops.iter().map(|op| {
        let ty = op.ty;
        // On the field's type, so a space its wrapper refuses is reported there rather than on the derive
        quote_spanned!(ty.span()=> <#ty as #kerros::__private::Wrapper>::DECLARED)
    });
    // At `variants`, so a space with none is reported there
    let has_variants = ops.iter().filter(|op| !op.variants.is_empty()).filter_map(|op| {
        let space = respanned(&op.old?.to_token_stream(), op.variants_span);
        let bound = respanned(&quote!(#kerros::__private::HasVariants), op.variants_span);
        Some(quote_spanned!(op.variants_span=> const _: fn() = || {
            fn has_variants<S: #bound>() {}
            has_variants::<#space>();
        };))
    });
    quote! {
        const _: () = {
            let migration = #ident {
                #(#fields: #wrappers,)*
            };
            let _ = (#(&migration.#fields,)*);
        };
        #(#has_variants)*
    }
}

/// Where `#[locked(…)]` goes: the struct's first token after its attributes
fn item_start(input: &DeriveInput) -> Span {
    match (&input.vis, &input.data) {
        (Visibility::Public(token), _) => token.span,
        (Visibility::Restricted(restricted), _) => restricted.pub_token.span,
        (Visibility::Inherited, Data::Struct(data)) => data.struct_token.span,
        _ => input.ident.span(),
    }
}
