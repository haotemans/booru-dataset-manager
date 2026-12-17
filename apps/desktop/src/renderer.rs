//! Keep renderer startup out of headless entry points. Only retry before the
//! one-shot app creator has been consumed: opening a catalog is not a probe.
use crate::diagnostics;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Dx12,
    Glow,
}

impl Backend {
    fn label(self) -> &'static str {
        match self {
            Self::Dx12 => "dx12",
            Self::Glow => "glow",
        }
    }
}

fn choices(args: &[String], windows: bool) -> Result<&'static [Backend], &'static str> {
    let mut mode = None;
    for (i, arg) in args.iter().enumerate() {
        let value = if arg == "--renderer" {
            args.get(i + 1)
                .map(String::as_str)
                .ok_or("missing --renderer value")?
        } else if let Some(value) = arg.strip_prefix("--renderer=") {
            value
        } else {
            continue;
        };
        if mode.replace(value).is_some() {
            return Err("specify --renderer only once");
        }
    }
    match mode.unwrap_or("auto") {
        "auto" if windows => Ok(&[Backend::Dx12, Backend::Glow]),
        "auto" | "glow" => Ok(&[Backend::Glow]),
        "dx12" if windows => Ok(&[Backend::Dx12]),
        "dx12" => Err("DX12 requires Windows"),
        _ => Err("expected --renderer auto, dx12 or glow"),
    }
}

#[cfg(windows)]
fn configure_dx12(options: &mut eframe::NativeOptions) {
    use eframe::egui_wgpu::SurfaceErrorAction;
    use std::sync::Arc;
    options.renderer = eframe::Renderer::Wgpu;
    let config = &mut options.wgpu_options;
    // DXGI also exposes the Microsoft software adapter on supported systems.
    // Do not select an OpenGL adapter through wgpu (no screenshot support).
    config.supported_backends = wgpu::Backends::DX12;
    config.power_preference = wgpu::PowerPreference::LowPower;
    config.desired_maximum_frame_latency = Some(1);
    let default_descriptor = config.device_descriptor.clone();
    config.device_descriptor = Arc::new(move |adapter| {
        let mut descriptor = default_descriptor(adapter);
        descriptor.memory_hints = wgpu::MemoryHints::MemoryUsage;
        descriptor
    });
    config.on_surface_error = Arc::new(|error| match error {
        // Dropping an outdated surface is normal while minimized; eframe
        // reconfigures it on resize. Recreate lost swap chains on reconnect.
        wgpu::SurfaceError::Lost => SurfaceErrorAction::RecreateSurface,
        _ => SurfaceErrorAction::SkipFrame,
    });
}

#[cfg(windows)]
fn can_fallback(order: &[Backend], app_pending: bool, failure: &eframe::Error) -> bool {
    order == [Backend::Dx12, Backend::Glow]
        && app_pending
        && matches!(failure, eframe::Error::Wgpu(_))
}

fn launch_backend(
    backend: Backend,
    title: &str,
    mut native: eframe::NativeOptions,
    create: &mut Option<eframe::AppCreator<'_>>,
) -> eframe::Result<()> {
    match backend {
        Backend::Glow => native.renderer = eframe::Renderer::Glow,
        #[cfg(windows)]
        Backend::Dx12 => configure_dx12(&mut native),
        #[cfg(not(windows))]
        Backend::Dx12 => unreachable!("DX12 is only selectable on Windows"),
    }
    let label = backend.label();
    diagnostics::event(format!("renderer={label} phase=starting"));
    // eframe's run_and_return reuses its thread-local event loop. Never
    // retry a panic on that loop. Preserve application panics unchanged.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eframe::run_native(
            title,
            native,
            Box::new(|cc| {
                #[cfg(windows)]
                if let Some(state) = &cc.wgpu_render_state {
                    let info = state.adapter.get_info();
                    diagnostics::event(format!(
                        "adapter={:?} type={:?} backend={:?} driver={:?}",
                        info.name, info.device_type, info.backend, info.driver
                    ));
                }
                diagnostics::event(format!("renderer={label} phase=ready"));
                create.take().expect("only one app may start")(cc)
            }),
        )
    }));
    match result {
        Ok(result) => result,
        Err(payload) if create.is_none() => std::panic::resume_unwind(payload),
        Err(_) => Err(eframe::Error::AppCreation(
            "native renderer initialization panicked; see the crash log".into(),
        )),
    }
}

fn launch(
    order: &[Backend],
    title: &str,
    options: eframe::NativeOptions,
    create: eframe::AppCreator<'_>,
) -> eframe::Result<()> {
    let mut create = Some(create);
    #[cfg(windows)]
    let fallback_options = options.clone();
    let result = launch_backend(order[0], title, options, &mut create);
    #[cfg(windows)]
    if let Err(error) = &result {
        if can_fallback(order, create.is_some(), error) {
            diagnostics::event(format!("renderer=dx12 fallback=glow error={error}"));
            return launch_backend(Backend::Glow, title, fallback_options, &mut create);
        }
    }
    result
}

pub(crate) fn run(
    args: &[String],
    title: &str,
    options: eframe::NativeOptions,
    create: eframe::AppCreator<'_>,
    interactive_logs: Option<&Path>,
) -> eframe::Result<()> {
    let result = choices(args, cfg!(windows))
        .map_err(|message| eframe::Error::AppCreation(message.into()))
        .and_then(|order| launch(order, title, options, create));
    if let Err(error) = &result {
        diagnostics::event(format!("native window failed: {error}"));
        if let Some(logs) = interactive_logs {
            let message = format!(
                "BDM 无法启动或继续显示窗口。\n{error}\n\n请检查图形驱动或远程桌面会话，或尝试 --renderer glow。\n日志：{}\n独立运行的 bdm.exe 后台任务不受此窗口退出影响。",
                logs.join("desktop.log").display()
            );
            eprintln!("{message}");
            #[cfg(windows)]
            bdm_windows_fs::show_desktop_error(&message);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_auto_uses_directx_then_glow_and_explicit_modes_are_strict() {
        assert_eq!(choices(&[], true).unwrap(), [Backend::Dx12, Backend::Glow]);
        assert_eq!(
            choices(&["--renderer=dx12".into()], true).unwrap(),
            [Backend::Dx12]
        );
        assert_eq!(
            choices(&["--renderer".into(), "glow".into()], true).unwrap(),
            [Backend::Glow]
        );
        assert_eq!(choices(&[], false).unwrap(), [Backend::Glow]);
        assert!(choices(&["--renderer=dx12".into()], false).is_err());
        assert!(choices(&["--renderer".into()], true).is_err());
        assert!(choices(&["--renderer=bogus".into()], true).is_err());
        assert!(choices(&["--renderer=auto".into(), "--renderer=glow".into()], true).is_err());
    }

    #[test]
    fn invalid_renderer_never_initializes_catalog() {
        let error = run(
            &["--renderer=invalid".into()],
            "test",
            Default::default(),
            Box::new(|_| panic!("must not create BDM")),
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("expected --renderer"));
    }

    #[cfg(windows)]
    #[test]
    fn window_retry_never_reopens_a_catalog_or_retries_application_errors() {
        let failed = eframe::Error::Wgpu(eframe::egui_wgpu::WgpuError::NoSuitableAdapterFound);
        let auto = choices(&[], true).unwrap();
        assert!(can_fallback(auto, true, &failed));
        assert!(!can_fallback(auto, false, &failed));
        assert!(!can_fallback(&[Backend::Dx12], true, &failed));
        let application_error = eframe::Error::AppCreation("catalog error".into());
        assert!(!can_fallback(auto, true, &application_error));
    }

    #[cfg(windows)]
    #[test]
    fn dx12_uses_low_power_and_recovers_lost_surfaces() {
        use eframe::egui_wgpu::SurfaceErrorAction;
        let mut native = eframe::NativeOptions::default();
        configure_dx12(&mut native);
        assert!(matches!(native.renderer, eframe::Renderer::Wgpu));
        let config = native.wgpu_options;
        assert_eq!(config.supported_backends, wgpu::Backends::DX12);
        assert_eq!(config.power_preference, wgpu::PowerPreference::LowPower);
        assert!(matches!(
            (config.on_surface_error)(wgpu::SurfaceError::Lost),
            SurfaceErrorAction::RecreateSurface
        ));
        assert!(matches!(
            (config.on_surface_error)(wgpu::SurfaceError::Outdated),
            SurfaceErrorAction::SkipFrame
        ));
    }
}
