//! Pages and widgets that are not the main window's own: settings, agents' helpers,
//! pickers, terminal, Helm, Argo CD, apply, cluster and workloads overviews.

pub mod a11y;
pub mod access_view;
pub mod api_requests;
pub mod apply_view;
pub mod argo;
pub mod argo_connect;
pub mod assistant_view;
pub mod cluster;
pub mod container_select;
pub mod ctx_picker;
pub mod dashboard;
pub mod data_edit;
pub mod field_docs;
pub mod helm;
pub mod helm_install;
pub mod kubeconfig_sources;
pub mod ns_picker;
pub mod page_filter;
pub mod page_header;
pub mod palette;
pub mod problems_view;
pub mod schema_form;
pub mod selectable;
pub mod settings_view;
pub mod terminal;
pub mod timeline_view;
pub mod upgrade_view;
pub mod whats_new;

use std::sync::{Arc, LazyLock};

use gpui_kit::{Image, ImageFormat, Img, Pixels, Styled as _, img};
use kube::Client;

/// A [`Tone`](crate::status::Tone) in the theme's colors.
pub trait ToneColor {
    /// The theme's color for it: green, muted, amber, red.
    fn color(self, cx: &gpui_kit::App) -> gpui_kit::Hsla;
}

impl ToneColor for crate::status::Tone {
    fn color(self, cx: &gpui_kit::App) -> gpui_kit::Hsla {
        use gpui_kit::component::ActiveTheme as _;
        let t = cx.theme();
        match self {
            Self::Good => t.success,
            Self::Done => t.muted_foreground,
            Self::Busy => t.warning,
            Self::Bad => t.danger,
        }
    }
}

/// What a page lists: each connected cluster with the namespaces to read there (`None`:
/// all of them at once; none: the cluster is left out).
pub type Scope = Vec<(String, Client, Vec<Option<String>>)>;

/// One list per cluster and namespace of `scope`: (what an error about it names,
/// context, client, namespace).
pub fn scope_lists(scope: Scope) -> Vec<(String, String, Client, Option<String>)> {
    let multi = scope.len() > 1;
    scope
        .into_iter()
        .flat_map(|(ctx, client, namespaces)| {
            namespaces.into_iter().map(move |ns| {
                let label = match &ns {
                    Some(ns) if multi => format!("{ctx}/{ns}"),
                    Some(ns) => ns.clone(),
                    None => ctx.clone(),
                };
                (label, ctx.clone(), client.clone(), ns)
            })
        })
        .collect()
}

/// The icon `name` in `color` as a plain `svg` element: what `Icon::new(name)` draws, sized
/// the same way (`.size_4()`...), without being a component, which costs a render of its own
/// on every frame (#1252, #1258). Its color is always given: an `svg` with none paints
/// nothing, where an `Icon` took its parent's text color.
pub fn glyph(name: impl gpui_kit::assets::IconNamed, color: gpui_kit::Hsla) -> gpui_kit::Svg {
    gpui_kit::svg().path(name.path()).flex_shrink_0().text_color(color)
}

/// The app's logo (the schooner, `assets/recouvrance.svg`) in its own colors.
pub fn logo(size: Pixels) -> Img {
    static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
        Arc::new(Image::from_bytes(ImageFormat::Svg, include_bytes!("../../assets/recouvrance.svg").to_vec()))
    });
    img(LOGO.clone()).size(size).flex_none()
}
