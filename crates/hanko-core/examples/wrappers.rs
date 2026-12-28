//! For `e2e/run.sh`: writes the wrappers and their list of folders as hanko would, but for the paths in the VM.
//! `cargo run -p hanko-core --example wrappers -- FOLDER`

use hanko_core::cliscope::{render_map, wrapper_script_with};
use hanko_core::forge::Forge;
use hanko_core::profiles::Profile;
use std::path::{Path, PathBuf};

fn main() {
    let out = PathBuf::from(std::env::args_os().nth(1).expect("Which folder?"));
    // The same places as in `e2e/guest.mjs`.
    let base = Path::new("/opt/hanko");
    for forge in [Forge::Github, Forge::Gitlab] {
        let real = Path::new("/opt/real").join(forge.cli());
        let script = wrapper_script_with(forge, Some(&real), base, Path::new("/opt/real/security"), None);
        std::fs::write(out.join(forge.cli()), script).unwrap();
    }
    let folder = |id: &str, forge: Option<Forge>, host: &str| Profile {
        id: id.into(),
        name: id.into(),
        directory: format!("/work/{id}/"),
        git_user_name: "A".into(),
        git_user_email: "a@example.org".into(),
        ssh_key_path: None,
        forge,
        forge_host: forge.map(|_| host.into()),
        config_file: None,
        linked: vec![],
    };
    let folders = [
        folder("github", Some(Forge::Github), "github.com"),
        folder("gitlab", Some(Forge::Gitlab), "git.test"),
        folder("signed-out", Some(Forge::Gitlab), "git.test"),
        folder("no-server", None, ""),
    ];
    std::fs::write(out.join("folders.tsv"), render_map(&folders, Path::new("/root"))).unwrap();
}
