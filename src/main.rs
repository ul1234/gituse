use std::{env, io, io::Write};

#[macro_use]
mod macros;
mod application;
mod backend;
mod mode;
mod platform;
mod tool;
mod ui;

fn main() {
    tool::log_init();

    // where the editor was, when it started the program
    let mut file = None;
    let mut line = 1;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match &arg[..] {
            "-h" | "--help" => {
                let name = env!("CARGO_PKG_NAME");
                let version = env!("CARGO_PKG_VERSION");
                println!("{} v{}", name, version);
                println!();
                println!("{}", env!("CARGO_PKG_DESCRIPTION"));
                println!();
                println!("\t-h --help\tprint this help message and exit");
                println!("\t-v --version\tprint version number and exit");
                println!("\t--file PATH\tabsolute path of the file the editor has open");
                println!("\t--line N\tline of that file the cursor of the editor is on");
            }
            "-v" | "--version" => {
                print!("{}", env!("CARGO_PKG_VERSION"));
            }
            "--file" => {
                file = args.next();
                continue;
            }
            // a line that is no number is no place either, the file alone is enough
            "--line" => {
                line = args.next().and_then(|text| text.parse().ok()).unwrap_or(1);
                continue;
            }
            arg => eprintln!("invalid argument '{}'", arg),
        }
        return;
    }

    let (root, backend) = match backend::backend_from_current_repository() {
        Some((root, backend)) => (root, backend),
        None => {
            // a failure code, so that a shell line can tell (a tab started for gituse stays open then)
            eprintln!(
                "no git repository here: {}",
                std::env::current_dir().map(|dir| dir.display().to_string()).unwrap_or_default()
            );
            std::process::exit(1);
        }
    };

    if std::env::set_current_dir(&root).is_err() {
        eprintln!("could not set current dir to {:?}", root);
        return;
    }

    let (platform, platform_event_reader) = match platform::Platform::new() {
        Some(platform) => platform,
        None => return,
    };

    {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();

        stdout.write_all(ui::BEGIN_TITLE_CODE).unwrap();
        stdout.write_all(root.as_os_str().to_string_lossy().as_bytes()).unwrap();
        stdout.write_all(ui::END_TITLE_CODE).unwrap();
        stdout.write_all(ui::ENTER_ALTERNATE_BUFFER_CODE).unwrap();
        stdout.write_all(ui::HIDE_CURSOR_CODE).unwrap();
        stdout.flush().unwrap();
    }

    let editor = file.and_then(|file| mode::EditorPos::new(&root, &file, line));
    application::run(platform_event_reader, backend, editor);

    {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();

        stdout.write_all(ui::RESET_STYLE_CODE).unwrap();
        stdout.write_all(ui::SHOW_CURSOR_CODE).unwrap();
        stdout.write_all(ui::EXIT_ALTERNATE_BUFFER_CODE).unwrap();
        stdout.flush().unwrap();
    }

    drop(platform);
}
