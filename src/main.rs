mod app;
mod immich;
mod import;
mod metadata;
mod project;
mod settings;
#[cfg(test)]
mod test_support;
mod thumbs;
mod video;

fn main() -> iced::Result {
    app::run()
}
