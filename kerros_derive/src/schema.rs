use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{DeriveInput, Error, GenericParam, LitInt, Path, Result, Token, WherePredicate, bracketed, parse_quote};

use crate::named_fields;

pub(crate) fn derive(input: &DeriveInput, kerros: &TokenStream) -> Result<TokenStream> {
    let History {
        migrations,
        at: list_at,
        after,
    } = history(input)?;
    let after = match after {
        Some(after) => quote!(::core::option::Option::Some(#after)),
        None => quote!(::core::option::Option::None),
    };
    let fields = named_fields(input, "Schema")?;
    if let (Some(param), [_, ..]) = (input.generics.params.first(), &migrations[..]) {
        let message = "a schema with migrations can't be generic, since its history is one fixed set of types";
        return Err(Error::new_spanned(param, message));
    }

    let mut groups = Vec::new();
    let mut stages = Vec::new();
    let mut placements = Vec::new();
    for field in fields {
        let ident = field.ident.as_ref().expect("the fields are named");
        let ty = &field.ty;
        let namespace = ident.unraw().to_string();
        groups.push(quote_spanned! {ty.span()=>
            #kerros::GroupDecl { name: #namespace, spaces: <#ty as #kerros::__private::StageGroup>::SPACES }
        });
        stages.push(quote_spanned! {ty.span()=>
            #ident: <#ty as #kerros::__private::StageGroup>::stage(&mut initializer.group(#namespace))?
        });
        placements.push(quote! {
            ::core::option::Option::Some((#namespace, name)) => <#ty as #kerros::__private::StageGroup>::placement(name)
        });
    }

    // A field's group can hang on the schema's parameters, so a generic schema's impl asks for each to be one
    let mut generics = input.generics.clone();
    if generics.params.iter().any(|param| matches!(param, GenericParam::Type(_))) {
        let bounds = fields.iter().map(|field| -> WherePredicate {
            let ty = &field.ty;
            parse_quote!(#ty: #kerros::__private::StageGroup)
        });
        generics.make_where_clause().predicates.extend(bounds);
    }
    let ident = &input.ident;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let runners = migrations.iter().map(|path| {
        let at = path.segments.last().map_or_else(|| path.span(), |last| last.ident.span());
        quote_spanned!(at=> #kerros::__private::runner::<#path>())
    });
    let runners = quote!(&[#(#runners,)*]);
    let schema = |migrations: TokenStream, states: TokenStream| {
        quote! {
            impl #impl_generics #kerros::Schema for #ident #ty_generics #where_clause {
                const MIGRATIONS: &'static [#kerros::MigrationDecl] = #migrations;
                const STATES: &'static [&'static [#kerros::GroupDecl]] = #states;
                const RUNNERS: &'static [#kerros::__private::MigrationRunner] = #runners;
                const AFTER: ::core::option::Option<u128> = #after;

                fn stage(
                    initializer: &mut #kerros::__private::DatabaseInitializer,
                ) -> #kerros::__private::anyhow::Result<Self> {
                    ::core::result::Result::Ok(Self {
                        #(#stages,)*
                    })
                }

                fn placement(full_name: &str) -> ::core::option::Option<#kerros::Placement> {
                    match full_name.split_once('/') {
                        #(#placements,)*
                        _ => ::core::option::Option::None,
                    }
                }
            }
        }
    };
    if migrations.is_empty() {
        return Ok(schema(quote!(&[]), quote!(&[&[#(#groups,)*]])));
    }

    // The history: one replay, whose error fails the build at the migration it's about, and whose states are copied out
    // of it at their own sizes, so `STATES` holds no more than it needs
    let count = migrations.len();
    // A migration's name, since stable Rust can't join a path's spans to underline all of it
    let spans: Vec<Span> = migrations
        .iter()
        .map(|path| path.segments.last().map_or_else(|| path.span(), |last| last.ident.span()))
        .collect();
    let declarations = migrations
        .iter()
        .zip(&spans)
        .map(|(path, &at)| quote_spanned!(at=> <#path as #kerros::MigrationSpaces>::DECLARATION));
    let spaces: Vec<_> = (0..count).map(|index| format_ident!("SPACES_{index}")).collect();
    let states: Vec<_> = (0..count).map(|index| format_ident!("STATE_{index}")).collect();
    let schema = schema(quote!(MIGRATIONS), quote!(&[#(&#states,)* GROUPS]));
    let migrateable = quote!(#kerros::__private::migrateable);
    let checks = spans.iter().enumerate().map(|(index, &at)| {
        let report = migrateable_lock::report_predecessor(
            &migrateable,
            at,
            &quote!(MIGRATIONS[#index].path),
            &quote!(MIGRATIONS[#index].hash),
            &quote!(#kerros::__private::predecessor(#after, MIGRATIONS, #index)),
        );
        quote_spanned! {at=>
            const _: () = match HISTORY.error {
                ::core::option::Option::Some(error) if error.at == #index => error.fail(),
                _ => {}
            };
            #report
        }
    });
    let indices = 0..count;
    // What `migrateable prune` needs to prune the list: where it's written, and how far it can go
    let names: Vec<String> = migrations
        .iter()
        .map(|path| path.segments.iter().map(|segment| segment.ident.to_string()).collect::<Vec<_>>().join("::"))
        .collect();
    let name = ident.unraw().to_string();
    let prune = migrateable_lock::report_pruned(
        &migrateable,
        list_at.expect("a list of migrations is written somewhere"),
        &quote!(::core::concat!(::core::module_path!(), "::", #name)),
        &quote!(#kerros::__private::prune_point(#after, MIGRATIONS)),
        &names,
    );
    Ok(quote! {
        const _: () = {
            const GROUPS: &[#kerros::GroupDecl] = &[#(#groups,)*];
            const MIGRATIONS: &[#kerros::MigrationDecl] = &[#(#declarations,)*];
            const CAPACITY: usize = #kerros::__private::capacity(GROUPS, MIGRATIONS);
            const HISTORY: #kerros::__private::History<CAPACITY, #count> =
                #kerros::__private::replay(#after, GROUPS, MIGRATIONS);
            #(
                const #spaces: [#kerros::SpaceDecl; HISTORY.space_count(#indices)] = HISTORY.spaces(#indices);
                const #states: [#kerros::GroupDecl; HISTORY.group_count(#indices)] = HISTORY.groups(#indices, &#spaces);
            )*

            #schema
            #(#checks)*
            #prune
        };
    })
}

/// What `#[schema(...)]` says about the history
#[derive(Default)]
struct History {
    /// `migrations = [...]`, the whole history in order. The replay refuses a migration listed twice, even by another
    /// path.
    migrations: Vec<Path>,
    /// Where `migrations` is written, which `migrateable prune` edits
    at: Option<Span>,
    /// `after = 0x…`, the identity of the newest migration pruned from the list, as `migrateable prune` writes it
    after: Option<u128>,
}

fn history(input: &DeriveInput) -> Result<History> {
    let mut history = History::default();
    for attr in input.attrs.iter().filter(|attr| attr.path().is_ident("schema")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("migrations") {
                let value = meta.value()?;
                let list;
                bracketed!(list in value);
                let listed = Punctuated::<Path, Token![,]>::parse_terminated(&list)?;
                if history.at.replace(meta.path.span()).is_some() {
                    return Err(meta.error("`migrations` is given twice"));
                }
                history.migrations = listed.into_iter().collect();
                return Ok(());
            }
            if meta.path.is_ident("after") {
                let after: LitInt = meta.value()?.parse()?;
                if history.after.replace(after.base10_parse()?).is_some() {
                    return Err(meta.error("`after` is given twice"));
                }
                return Ok(());
            }
            Err(meta.error("expected `migrations` or `after`"))
        })?;
    }
    Ok(history)
}
