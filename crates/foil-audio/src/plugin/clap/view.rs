//! The view of a CLAP plug-in.

use std::ffi::CString;

use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiSize, PluginGui, Window as ParentWindow,
};
use winit::window::Window;

use super::{
    super::host::{Extent, View},
    unit::Clap,
};

pub(super) struct ClapView(PluginGui);

fn supported(
    plugin: &mut Clap,
    is_floating: bool,
) -> Option<(PluginGui, GuiConfiguration<'static>)> {
    let gui = plugin.gui?;
    let configuration = GuiConfiguration {
        api_type: GuiApiType::default_for_current_platform()?,
        is_floating,
    };
    gui.is_api_supported(&plugin.instance.plugin_handle(), configuration)
        .then_some((gui, configuration))
}

impl View for ClapView {
    type Plugin = Clap;

    fn create(plugin: &mut Clap) -> Option<Self> {
        let (gui, embedded) = supported(plugin, false)?;
        gui.create(&plugin.instance.plugin_handle(), embedded)
            .ok()?;
        Some(Self(gui))
    }

    fn attach(&mut self, plugin: &mut Clap, window: &Window) -> bool {
        let handle = plugin.instance.plugin_handle();
        // SAFETY: The host destroys the plug-in's view before the window it was put into.
        let attached = ParentWindow::from_window(window)
            .is_some_and(|parent| unsafe { self.0.set_parent(&handle, parent) }.is_ok());
        if attached && self.0.show(&handle).is_err() {
            // Some plug-ins report a failure although their view is there.
            eprintln!("The plug-in could not confirm that its view is shown");
        }
        attached
    }

    fn float(plugin: &mut Clap, title: &str) -> Option<Self> {
        let (gui, floating) = supported(plugin, true)?;
        let handle = plugin.instance.plugin_handle();
        gui.create(&handle, floating).ok()?;
        if let Ok(title) = CString::new(title) {
            gui.suggest_title(&handle, &title);
        }
        if gui.show(&handle).is_err() {
            gui.destroy(&handle);
            return None;
        }
        Some(Self(gui))
    }

    fn show_again(&self, plugin: &mut Clap) -> bool {
        self.0.show(&plugin.instance.plugin_handle()).is_ok()
    }

    fn size(&self, plugin: &mut Clap) -> Option<Extent> {
        let GuiSize { width, height } = self.0.get_size(&plugin.instance.plugin_handle())?;
        Some(Extent { width, height })
    }

    fn is_resizable(&self, plugin: &mut Clap) -> bool {
        self.0.can_resize(&plugin.instance.plugin_handle())
    }

    fn resize(&mut self, plugin: &mut Clap, Extent { width, height }: Extent) -> Option<Extent> {
        let handle = plugin.instance.plugin_handle();
        let size = GuiSize { width, height };
        let size = self.0.adjust_size(&handle, size).unwrap_or(size);
        self.0.set_size(&handle, size).ok()?;
        Some(Extent {
            width: size.width,
            height: size.height,
        })
    }

    fn set_scale(&mut self, plugin: &mut Clap, scale: f64) {
        if self
            .0
            .set_scale(&plugin.instance.plugin_handle(), scale)
            .is_err()
        {
            eprintln!("The plug-in scales its own window");
        }
    }

    fn close(self, plugin: &mut Clap) {
        self.0.destroy(&plugin.instance.plugin_handle());
    }
}
