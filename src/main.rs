//! Tabpak in a terminal (`tabpak help`). The window is the `tabpak-desktop` package.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match tabpak::cli::run(&args) {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
