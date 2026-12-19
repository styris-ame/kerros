use std::collections::HashMap;

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{DeriveInput, Error, Expr, Ident, LitStr, Result, Type, Visibility, parse_quote};

use crate::{named_fields, type_text};

/// A field of a `SpaceGroup` struct, and how it stages
struct Space<'a> {
    ident: &'a Ident,
    ty: &'a Type,
    name: LitStr,
    options: Option<Expr>,
    /// The derivation that rebuilds the space, if it's derived
    derived_by: Option<Type>,
}

pub(crate) fn derive(input: &DeriveInput, kerros: &TokenStream) -> Result<TokenStream> {
    let spaces = named_fields(input, "SpaceGroup")?.iter().map(space).collect::<Result<Vec<_>>>()?;
    check_names(&spaces)?;

    let declarations = spaces.iter().map(|space| {
        let Space {
            ty,
            name,
            ..
        } = space;
        let derived = space.derived_by.is_some();
        let type_text = type_text(ty);
        quote! {
            #kerros::SpaceDecl {
                name: #name,
                hash: <#ty as #kerros::SpaceType>::HASH,
                derived: #derived,
                type_text: #type_text,
            }
        }
    });
    let options = |space: &Space| match &space.options {
        Some(options) => quote!(::core::convert::Into::into(#options)),
        None => quote_spanned!(space.ty.span()=> <_ as #kerros::__private::DefaultOptions>::default_options()),
    };
    let placements = spaces.iter().map(|space| {
        let Space {
            ty,
            name,
            ..
        } = space;
        let options = options(space);
        quote!(#name => #kerros::__private::placement::<#ty, _>(#options))
    });
    let stages = spaces.iter().map(|space| {
        let Space {
            ident,
            ty,
            name,
            ..
        } = space;
        let options = options(space);
        let derived_by = match &space.derived_by {
            Some(derivation) => {
                quote!(::core::option::Option::Some(<#derivation as #kerros::__private::Derivation>::NAME))
            }
            None => quote!(::core::option::Option::None),
        };
        quote! {
            #ident: group.stage::<#ty, _>(#name, #options, #derived_by)?
        }
    });
    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let view = view_predicate(input)?.map(|predicate| view(input, &spaces, &predicate));
    Ok(quote! {
        #view

        impl #impl_generics #kerros::__private::StageGroup for #ident #ty_generics #where_clause {
            const SPACES: &'static [#kerros::SpaceDecl] = &[#(#declarations,)*];

            fn stage(group: &mut #kerros::__private::SpaceGroup<'_>) -> #kerros::__private::anyhow::Result<Self> {
                ::core::result::Result::Ok(Self {
                    #(#stages,)*
                })
            }

            fn placement(name: &str) -> ::core::option::Option<#kerros::Placement> {
                match name {
                    #(#placements,)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    })
}

/// The cfg predicate of the struct's `#[spaces(view(...))]`, if it has one, as written. The crate deriving it checks
/// and evaluates it, against its own features.
fn view_predicate(input: &DeriveInput) -> Result<Option<TokenStream>> {
    let mut predicate = None;
    for attr in input.attrs.iter().filter(|attr| attr.path().is_ident("spaces")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("view") {
                return Err(meta.error("expected `view`"));
            }
            let content;
            syn::parenthesized!(content in meta.input);
            let written: TokenStream = content.parse()?;
            if written.is_empty() {
                return Err(meta.error("`view` needs a cfg predicate, like `view(feature = \"testkit\")`"));
            }
            if predicate.replace(written).is_some() {
                return Err(meta.error("`view` is given twice"));
            }
            Ok(())
        })?;
    }
    Ok(predicate)
}

/// The `{Group}Spaces` view of every space by reference, and the `spaces()` that makes it, both compiled only where
/// `predicate` holds. They're as visible as the group, but never past its crate.
fn view(input: &DeriveInput, spaces: &[Space<'_>], predicate: &TokenStream) -> TokenStream {
    let group = &input.ident;
    let view = format_ident!("{group}Spaces");
    let vis = match &input.vis {
        Visibility::Public(_) => quote!(pub(crate)),
        vis => vis.to_token_stream(),
    };
    let doc = format!("Every space of [`{group}`], by reference");
    let (idents, types): (Vec<_>, Vec<_>) = spaces.iter().map(|space| (space.ident, space.ty)).unzip();

    let mut view_generics = input.generics.clone();
    view_generics.params.insert(0, parse_quote!('a));
    let (view_impl_generics, view_ty_generics, _) = view_generics.split_for_impl();
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    quote! {
        #[cfg(#predicate)]
        #[doc = #doc]
        #[allow(dead_code, reason = "the view holds every space, whichever of them its code reads")]
        #vis struct #view #view_impl_generics #where_clause {
            #(#vis #idents: &'a #types,)*
        }

        #[cfg(#predicate)]
        impl #impl_generics #group #ty_generics #where_clause {
            /// Every space of the group, for code the `view` condition admits.
            #[allow(dead_code, reason = "code the condition admits may not need the view")]
            #vis fn spaces<'a>(&'a self) -> #view #view_ty_generics {
                #view {
                    #(#idents: &self.#idents,)*
                }
            }
        }
    }
}

fn space(field: &syn::Field) -> Result<Space<'_>> {
    let ident = field.ident.as_ref().ok_or_else(|| Error::new_spanned(field, "`SpaceGroup` needs named fields"))?;
    let mut name = None;
    let mut options = None;
    let mut derived_by = None;
    for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("space")) {
        attr.parse_nested_meta(|meta| {
            let key = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
            let taken = match key.as_str() {
                "name" => name.replace(meta.value()?.parse()?).is_some(),
                "options" => options.replace(meta.value()?.parse()?).is_some(),
                "derived_by" => derived_by.replace(meta.value()?.parse()?).is_some(),
                _ => return Err(meta.error("expected `name`, `options` or `derived_by`")),
            };
            if taken {
                return Err(meta.error(format!("`{key}` is given twice")));
            }
            Ok(())
        })?;
    }
    let name: LitStr = name.unwrap_or_else(|| LitStr::new(&ident.unraw().to_string(), ident.span()));
    let value = name.value();
    if value.is_empty() || value.contains(['/', '.']) {
        return Err(Error::new(name.span(), "a space name can't be empty or hold a '/' or a '.'"));
    }
    Ok(Space {
        ident,
        ty: &field.ty,
        name,
        options,
        derived_by,
    })
}

/// Every space needs a name of its own
fn check_names(spaces: &[Space<'_>]) -> Result<()> {
    let mut names: HashMap<String, &Ident> = HashMap::new();
    for space in spaces {
        if let Some(other) = names.insert(space.name.value(), space.ident) {
            let message = format!(
                "`{other}` and `{}` are both named `{}`, but every space needs a name of its own",
                space.ident,
                space.name.value()
            );
            return Err(Error::new(space.name.span(), message));
        }
    }
    Ok(())
}
