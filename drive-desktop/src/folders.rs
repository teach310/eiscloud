//! `eisdrive-app` のフォルダの一覧と切り替えを、設定画面（`eisdrive_menu::settings`）の型に写す。
//! 写すだけで、決まりは持たない。

use eisdrive_app::{Area, AreaFolders, Closed, Folder, Listing, Refused, Switch, Switched};
use eisdrive_menu::settings;

fn group(area: Area) -> settings::Group {
    match area {
        Area::Mine => settings::Group::Own,
        Area::Family => settings::Group::Family,
    }
}

/// 画面で押されたまとまり
pub fn area(group: settings::Group) -> Area {
    match group {
        settings::Group::Own => Area::Mine,
        settings::Group::Family => Area::Family,
    }
}

fn folder(folder: &Folder) -> settings::Folder {
    let Folder { id, parent, name, switch, size } = folder;
    let state = match switch {
        Switch::On => settings::State::On,
        Switch::Off => settings::State::Off,
        Switch::Removing => settings::State::Removing,
        Switch::UpperOff => settings::State::UpperOff,
    };
    settings::Folder { id: id.clone(), parent: parent.clone(), name: name.clone(), state, size: *size }
}

fn closed(closed: Closed) -> settings::Closed {
    match closed {
        Closed::Paused => settings::Closed::Paused,
        Closed::Stopped(reason) => settings::Closed::Stopped(reason),
        Closed::NotReady => settings::Closed::NotReady,
        Closed::Records => settings::Closed::Records,
    }
}

pub fn listing(listing: &Listing) -> Vec<settings::Area> {
    listing
        .iter()
        .map(|AreaFolders { area, folders }| settings::Area {
            group: group(*area),
            folders: match folders {
                Ok(folders) => Ok(folders.iter().map(folder).collect()),
                Err(why) => Err(closed(*why)),
            },
        })
        .collect()
}

fn refused(refused: Refused) -> settings::Refused {
    match refused {
        Refused::NotReady => settings::Refused::NotReady,
        Refused::Gone => settings::Refused::Gone,
        Refused::UpperOff => settings::Refused::UpperOff,
        Refused::NoSpace { need, free } => settings::Refused::NoSpace { need, free },
        Refused::SpaceUnknown => settings::Refused::SpaceUnknown,
        Refused::Records => settings::Refused::Records,
        Refused::NotRunning => settings::Refused::NotRunning,
    }
}

/// 結果を、画面の行、向き、成否にする
pub fn switched(switched: &Switched) -> (settings::Key, bool, Result<(), settings::Refused>) {
    let Switched { area, id, on, result } = switched;
    (settings::Key { group: group(*area), id: id.clone() }, *on, result.map_err(refused))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 一覧は_まとまりと順と中身を変えずに写す() {
        let item = |id: &str, parent: Option<&str>, switch| Folder {
            id: id.into(),
            parent: parent.map(Into::into),
            name: format!("名{id}"),
            switch,
            size: 7,
        };
        let from = vec![
            AreaFolders {
                area: Area::Mine,
                folders: Ok(vec![
                    item("a", None, Switch::On),
                    item("b", Some("a"), Switch::Off),
                    item("c", Some("b"), Switch::UpperOff),
                    item("d", None, Switch::Removing),
                ]),
            },
            AreaFolders { area: Area::Family, folders: Err(Closed::NotReady) },
        ];
        let to = listing(&from);
        assert_eq!(to.iter().map(|a| a.group).collect::<Vec<_>>(), [settings::Group::Own, settings::Group::Family]);
        let folders = to[0].folders.as_ref().unwrap();
        let got: Vec<_> = folders
            .iter()
            .map(|f| (f.id.to_string(), f.parent.as_ref().map(ToString::to_string), f.name.as_str(), f.state, f.size))
            .collect();
        use settings::State::*;
        assert_eq!(
            got,
            [
                ("a".into(), None, "名a", On, 7),
                ("b".into(), Some("a".into()), "名b", Off, 7),
                ("c".into(), Some("b".into()), "名c", UpperOff, 7),
                ("d".into(), None, "名d", Removing, 7),
            ]
        );
        assert_eq!(to[1].folders, Err(settings::Closed::NotReady));
    }

    #[test]
    fn 結果は_同じ行と向きに返す() {
        for (from, to) in [(Area::Mine, settings::Group::Own), (Area::Family, settings::Group::Family)] {
            assert_eq!(area(to), from);
            let (key, on, result) =
                switched(&Switched { area: from, id: "a".into(), on: true, result: Err(Refused::NoSpace { need: 9, free: 1 }) });
            assert_eq!((key.group, key.id.to_string().as_str(), on), (to, "a", true));
            assert_eq!(result, Err(settings::Refused::NoSpace { need: 9, free: 1 }));
        }
    }
}
