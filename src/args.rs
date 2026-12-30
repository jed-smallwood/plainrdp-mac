//! Turns a connection's settings into FreeRDP's arguments.

use crate::profile::{Audio, CertPolicy, Network, Profile};

/// The desktop's size in pixels, and the scale in percent.
pub type Size = (u32, u32, u32);

/// Everything but the password, which is given when FreeRDP asks for it, so that
/// it's never among the arguments. Fails with what's wrong, in words.
pub fn build(p: &Profile, (width, height, scale): Size) -> Result<Vec<String>, String> {
    let mut args = vec![format!("/v:{}", p.host.trim())];
    if !p.username.is_empty() {
        args.push(format!("/u:{}", p.username));
    }
    if !p.domain.is_empty() {
        args.push(format!("/d:{}", p.domain));
    }
    match p.size {
        Some((w, h)) => args.push(format!("/size:{}x{}", w.max(200) & !1, h.max(200))),
        None => {
            args.push(format!("/size:{width}x{height}"));
            args.push(format!("/scale-desktop:{scale}"));
        }
    }
    if follows_window(p) {
        args.push("+dynamic-resolution".into());
    }
    args.push(format!("/bpp:{}", p.color_depth));
    args.push(if p.clipboard { "+clipboard" } else { "-clipboard" }.into());
    args.push(
        match p.audio {
            Audio::Local => "/sound",
            Audio::Remote => "/audio-mode:server",
            Audio::Off => "/audio-mode:none",
        }
        .into(),
    );
    if p.microphone {
        args.push("/microphone".into());
    }
    if p.printers {
        args.push("/printer".into());
    }
    if p.share_home
        && let Some(home) = std::env::home_dir()
    {
        args.push(format!("/drive:Home,{}", home.display()));
    }
    // Without a user of its own, the gateway gets the computer's.
    if !p.gateway.trim().is_empty() {
        args.push(format!("/gateway:g:{}", p.gateway.trim()));
    }
    args.push(
        match p.network {
            Network::Auto => "/network:auto",
            Network::Lan => "/network:lan",
            Network::Broadband => "/network:broadband",
            Network::Modem => "/network:modem",
        }
        .into(),
    );
    match p.certificates {
        CertPolicy::Ask => {}
        CertPolicy::TrustFirstUse => args.push("/cert:tofu".into()),
        CertPolicy::Ignore => args.push("/cert:ignore".into()),
    }

    let extra = shlex::split(&p.extra_args).ok_or("The extra arguments have a quote that isn’t closed.")?;
    // GNOME Remote Desktop needs it. Extra arguments that set it win.
    let sets_gfx = extra.iter().any(|a| {
        let name = a.trim_start_matches(['/', '+', '-']);
        name.len() < a.len() && (name == "gfx" || name.starts_with("gfx:"))
    });
    if !sets_gfx {
        args.push("/gfx".into());
    }
    args.extend(extra);
    if args.iter().any(|a| a.contains(['\n', '\0'])) {
        return Err("The settings can’t contain a line break.".into());
    }
    Ok(args)
}

/// Whether the desktop changes size with the window. One of a fixed size is
/// scaled instead.
pub fn follows_window(p: &Profile) -> bool {
    p.dynamic_resolution && p.size.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = (1600, 900, 200);

    #[test]
    fn a_plain_connection() {
        let args = build(&Profile::new_for_host("pc"), SIZE).unwrap();
        assert_eq!(
            args.join(" "),
            "/v:pc /size:1600x900 /scale-desktop:200 +dynamic-resolution /bpp:32 +clipboard /sound /network:auto /gfx"
        );
    }

    #[test]
    fn devices_are_shared_only_if_asked() {
        let p = Profile {
            microphone: true,
            printers: true,
            ..Profile::new_for_host("pc")
        };
        let args = build(&p, SIZE).unwrap();
        assert!(args.contains(&"/microphone".into()) && args.contains(&"/printer".into()));
        let args = build(&Profile::new_for_host("pc"), SIZE).unwrap();
        assert!(!args.iter().any(|a| a.contains("microphone") || a.contains("printer")));
    }

    #[test]
    fn a_fixed_size_stays() {
        let p = Profile {
            size: Some((1921, 1080)),
            ..Profile::new_for_host("pc")
        };
        assert!(!follows_window(&p));
        let args = build(&p, SIZE).unwrap();
        assert!(args.contains(&"/size:1920x1080".into()));
        assert!(!args.iter().any(|a| a.contains("dynamic") || a.contains("scale")));
    }

    #[test]
    fn extra_arguments_win() {
        let with = |extra: &str| {
            build(
                &Profile {
                    extra_args: extra.into(),
                    ..Profile::new_for_host("pc")
                },
                SIZE,
            )
        };
        let args = with("/gfx:AVC444 '/app:program:a b'").unwrap();
        assert!(!args.contains(&"/gfx".into()));
        assert!(args.contains(&"/app:program:a b".into()));
        assert!(with("-gfx-small-cache").unwrap().contains(&"/gfx".into()));
        assert!(with("'open").is_err());
    }
}
