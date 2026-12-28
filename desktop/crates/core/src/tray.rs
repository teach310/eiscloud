//! メニューバーのアイコンとメニュー。どの画面の部品とも一緒に使う。

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::control::Action;
use crate::icon::{self, Status};

pub struct Tray {
    icon: TrayIcon,
    states: Vec<(Status, CheckMenuItem)>,
}

type Failure = Box<dyn std::error::Error>;

fn image(status: Status) -> Result<Icon, Failure> {
    Ok(Icon::from_rgba(icon::draw(status), icon::SIZE, icon::SIZE)?)
}

impl Tray {
    /// 画面の仕組み（イベントループ）が動き始めてから、主スレッドで呼ぶ
    pub fn new(send: impl Fn(Action) + Send + Sync + 'static) -> Result<Tray, Failure> {
        let menu = Menu::new();
        let mut states = Vec::new();
        for status in Status::ALL {
            let item = CheckMenuItem::with_id(status.key(), status.label(), true, status == Status::Waiting, None);
            menu.append(&item)?;
            states.push((status, item));
        }
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id("open", "設定…", true, None))?;
        menu.append(&MenuItem::with_id("quit", "eisdrive 試作を終了", true, None))?;
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            if let Some(action) = Action::parse(event.id().as_ref()) {
                send(action);
            }
        })));
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon_templated(image(Status::Waiting)?)
            .with_tooltip("eisdrive 試作：待ち")
            .build()?;
        Ok(Tray { icon, states })
    }

    pub fn show(&self, status: Status) {
        for (each, item) in &self.states {
            item.set_checked(*each == status);
        }
        if let Ok(image) = image(status) {
            let _ = self.icon.set_icon_templated(Some(image));
        }
        let _ = self.icon.set_tooltip(Some(format!("eisdrive 試作：{}", status.label())));
    }
}
