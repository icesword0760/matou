use std::sync::{Arc, OnceLock};

use gpui::{prelude::*, *};

pub const PROVIDER_LOGO_SIZE: f32 = 32.;

#[derive(Clone, Copy)]
pub enum ProviderLogoSize {
    Row,
    Dialog,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderBrand {
    Claude,
    OpenAi,
    Antigravity,
    DeepSeek,
    Glm,
    Kimi,
    MiniMax,
}

enum Artwork {
    Svg(&'static str, u32),
    Png(&'static OnceLock<Arc<Image>>, &'static [u8]),
}

impl ProviderBrand {
    pub fn for_subscription(kind: &str) -> Option<Self> {
        match kind {
            "codex" => Some(Self::OpenAi),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }

    pub fn identify(
        subscription: Option<&str>,
        built_in_id: Option<&str>,
        endpoint: &str,
    ) -> Option<Self> {
        if let Some(brand) = subscription.and_then(Self::for_subscription) {
            return Some(brand);
        }
        match built_in_id {
            Some("anthropic-official") => return Some(Self::Claude),
            Some("openai-official") => return Some(Self::OpenAi),
            _ => {}
        }

        let endpoint = gpui::http_client::Url::parse(endpoint.trim()).ok()?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            return None;
        }
        match endpoint.host_str()? {
            "api.anthropic.com" => Some(Self::Claude),
            "api.openai.com" => Some(Self::OpenAi),
            "api.deepseek.com" => Some(Self::DeepSeek),
            "open.bigmodel.cn" | "api.z.ai" => Some(Self::Glm),
            "api.moonshot.cn" | "api.moonshot.ai" | "api.kimi.com" => Some(Self::Kimi),
            "api.minimax.cn" | "api.minimax.io" | "api.minimaxi.com" => Some(Self::MiniMax),
            _ => None,
        }
    }

    pub fn tile(self, size: ProviderLogoSize, dark: bool) -> Div {
        let (size, radius, mark_size) = match size {
            ProviderLogoSize::Row => (PROVIDER_LOGO_SIZE, 8., 20.),
            ProviderLogoSize::Dialog => (38., 9., 22.),
        };
        div()
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius))
            .bg(rgba(if dark { 0x262a31ff } else { 0xffffffff }))
            .border_1()
            .border_color(rgba(if dark { 0xffffff1a } else { 0x0f172a18 }))
            .child(self.mark(mark_size, dark))
    }

    pub fn mark(self, size: f32, dark: bool) -> AnyElement {
        match self.artwork(dark) {
            Artwork::Svg(path, color) => svg()
                .path(path)
                .size(px(size))
                .flex_none()
                .text_color(rgb(color))
                .into_any_element(),
            Artwork::Png(cache, bytes) => {
                let image = cache
                    .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec())));
                img(Arc::clone(image))
                    .size(px(size))
                    .flex_none()
                    .into_any_element()
            }
        }
    }

    fn artwork(self, dark: bool) -> Artwork {
        static ANTIGRAVITY: OnceLock<Arc<Image>> = OnceLock::new();
        static KIMI_LIGHT: OnceLock<Arc<Image>> = OnceLock::new();
        static KIMI_DARK: OnceLock<Arc<Image>> = OnceLock::new();
        static MINIMAX: OnceLock<Arc<Image>> = OnceLock::new();

        let tint = |light, night| if dark { night } else { light };
        match self {
            Self::Claude => Artwork::Svg("icons/provider-claude.svg", tint(0xd97757, 0xe08a6c)),
            Self::OpenAi => Artwork::Svg("icons/provider-codex.svg", tint(0x111827, 0xededed)),
            Self::DeepSeek => Artwork::Svg("icons/provider-deepseek.svg", tint(0x4d6bfe, 0x6984ff)),
            Self::Glm => Artwork::Svg("icons/provider-glm.svg", tint(0x3859ff, 0x6b84ff)),
            Self::Antigravity => Artwork::Png(
                &ANTIGRAVITY,
                include_bytes!("../assets/icons/provider-antigravity.png"),
            ),
            Self::Kimi if dark => Artwork::Png(
                &KIMI_DARK,
                include_bytes!("../assets/icons/provider-kimi-dark.png"),
            ),
            Self::Kimi => Artwork::Png(
                &KIMI_LIGHT,
                include_bytes!("../assets/icons/provider-kimi-light.png"),
            ),
            Self::MiniMax => Artwork::Png(
                &MINIMAX,
                include_bytes!("../assets/icons/provider-minimax.png"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ProviderBrand::*, *};
    use crate::assets::NativeAssets;

    #[::core::prelude::v1::test]
    fn subscription_and_builtin_identity_take_precedence() {
        let endpoint = "https://api.deepseek.com/anthropic/";
        assert_eq!(
            ProviderBrand::identify(Some("codex"), Some("anthropic-official"), endpoint),
            Some(OpenAi)
        );
        assert_eq!(
            ProviderBrand::identify(Some("antigravity"), None, ""),
            Some(Antigravity)
        );
        assert_eq!(
            ProviderBrand::identify(None, Some("anthropic-official"), ""),
            Some(Claude)
        );
        assert_eq!(
            ProviderBrand::identify(None, Some("openai-official"), endpoint),
            Some(OpenAi)
        );
    }

    #[::core::prelude::v1::test]
    fn official_hosts_work_across_protocols_and_private_hosts_fall_back() {
        for (endpoint, expected) in [
            ("https://api.anthropic.com/v1/messages", Some(Claude)),
            ("https://API.OPENAI.COM:443/v1/", Some(OpenAi)),
            ("https://api.deepseek.com/anthropic/", Some(DeepSeek)),
            ("https://api.deepseek.com/v1/", Some(DeepSeek)),
            ("https://open.bigmodel.cn/api/anthropic", Some(Glm)),
            ("https://api.z.ai/api/paas/v4", Some(Glm)),
            ("https://api.moonshot.cn/v1", Some(Kimi)),
            ("https://api.moonshot.ai/v1", Some(Kimi)),
            ("https://api.kimi.com/", Some(Kimi)),
            ("https://api.minimax.cn/anthropic", Some(MiniMax)),
            ("https://api.minimax.io/v1", Some(MiniMax)),
            ("https://api.minimaxi.com/", Some(MiniMax)),
            ("https://api.deepseek.com.example.org/v1", None),
            ("https://private.example.org/api.deepseek.com", None),
            ("https://private.example.org@api.deepseek.com/v1", None),
            ("ftp://api.deepseek.com/v1", None),
            ("", None),
        ] {
            assert_eq!(
                ProviderBrand::identify(None, None, endpoint),
                expected,
                "{endpoint}"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn all_brand_artwork_rasterizes_with_transparent_and_visible_pixels() {
        let cx = TestAppContext::single();
        let renderer = cx.update(|cx| cx.svg_renderer());
        for dark in [false, true] {
            for brand in [Claude, OpenAi, Antigravity, DeepSeek, Glm, Kimi, MiniMax] {
                let (format, bytes) = match brand.artwork(dark) {
                    Artwork::Svg(path, _) => (
                        ImageFormat::Svg,
                        NativeAssets.load(path).unwrap().unwrap().into_owned(),
                    ),
                    Artwork::Png(_, bytes) => (ImageFormat::Png, bytes.to_vec()),
                };
                let image = Image::from_bytes(format, bytes)
                    .to_image_data(renderer.clone())
                    .unwrap_or_else(|error| panic!("{brand:?} ({dark}) failed to render: {error}"));
                let pixels = image.as_bytes(0).unwrap();
                assert!(
                    pixels.chunks_exact(4).any(|pixel| pixel[3] == 0),
                    "{brand:?}"
                );
                assert!(
                    pixels.chunks_exact(4).any(|pixel| pixel[3] == 255),
                    "{brand:?}"
                );
                if matches!(brand, Kimi | MiniMax) {
                    assert_eq!(
                        image.size(0),
                        gpui::size(128.into(), 128.into()),
                        "{brand:?}"
                    );
                }
            }
        }
    }
}
