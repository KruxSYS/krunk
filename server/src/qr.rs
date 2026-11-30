//! QR codes as SVG, rendered on the server so the pages need no QR library (TOTP setup, the
//! sign-in link of `link/authorize`, and "Add a device").

/// An SVG document of `data`, at least 200×200 with the quiet zone; `None` if it doesn't fit.
pub fn svg(data: &str) -> Option<String> {
    let code = qrcode::QrCode::new(data.as_bytes()).ok()?;
    Some(code.render::<qrcode::render::svg::Color>().min_dimensions(200, 200).quiet_zone(true).build())
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_a_link() {
        let s = super::svg("https://krunk.kruxsys.com/pair#AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").unwrap();
        assert!(s.contains("<svg") && s.ends_with("</svg>"), "{s}");
        assert!(!s.contains("<script"));
        // The site's allowlist (account.js showQr, audit A1-08) takes only these: keep in step.
        let body = s.trim_start_matches(|c| c != '<').split_once("?>").map_or(s.as_str(), |(_, b)| b);
        for tag in body.split('<').skip(1).filter(|t| !t.starts_with('/')) {
            let name: String = tag.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            assert!(["svg", "path", "rect"].contains(&name.as_str()), "tag {name}");
            for attr in tag.split_whitespace().skip(1).filter_map(|a| a.split_once('=')).map(|(n, _)| n) {
                let ok = ["xmlns", "version", "width", "height", "viewBox", "shape-rendering", "fill", "d", "x", "y"];
                assert!(ok.contains(&attr), "attribute {attr} on {name}");
            }
        }
    }
}
