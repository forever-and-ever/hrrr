use egui_tester::PixelRegion;

use std::time::Duration;

use egui_tester::{
    AppCommand, Button, Frame, Key, Network, Result, WindowQuery, X11Session, demand,
};

use crate::{
    harness::{Harness, TITLE},
    observation::Observation,
};

const TRAY: &str = "HRRR tray";
const MENU: &str = "HRRR tray menu";

pub fn run(harness: &Harness<'_>) -> Result<()> {
    let _config = harness.testbed.create_private_dir("xdg/config/hrrr")?;
    let _preferences = harness
        .testbed
        .write_private("xdg/config/hrrr/config.toml", b"close_minimizes = true\n")?;
    let manager = harness.testbed.launch(
        AppCommand::new("/usr/bin/i3")
            .args(["-c", "/test/fixtures/i3.config"])
            .network(Network::Deny)
            .runtime(Duration::from_secs(45)),
    )?;
    let controller = harness.testbed.x11()?;
    manager.wait_until(Duration::from_secs(10), "i3bar to claim the screen", || {
        Ok(controller.find_window("i3bar")?.is_some())
    })?;

    let app = harness.launch(true)?;
    let mut witness = app.witness()?.typed::<Observation>();
    let _ready = witness.wait_surface_presented(&app, Duration::from_secs(15))?;
    let main = controller.wait_window_query(
        &app,
        WindowQuery::title_exact(TITLE),
        Duration::from_secs(15),
    )?;
    let tray = controller.wait_window_query(
        &app,
        WindowQuery::title_exact(TRAY),
        Duration::from_secs(10),
    )?;
    controller.focus(&main)?;
    let _close = controller.close(&main)?;
    app.wait_until(
        Duration::from_secs(5),
        "window to hide into the tray",
        || {
            Ok(controller
                .find_windows(&WindowQuery::title_exact(TITLE))?
                .is_empty())
        },
    )?;
    let window = WindowQuery::title_exact(TITLE);
    relaunch(harness)?;
    let activated = controller.wait_window_query(&app, window.clone(), Duration::from_secs(5))?;
    demand(
        activated.id() == main.id(),
        "activation replaced the concealed window",
    )?;
    let session = harness
        .testbed
        .x11_session(&app, window.clone(), Duration::from_secs(2))?;
    rendered(harness, &session, "instance-restored.png")?;

    relaunch(harness)?;
    demand(
        controller.find_windows(&window)? == [activated],
        "activation of a visible window created a rival or replaced the original",
    )?;
    // Send a real key without the controller focusing the window.
    let before = session.capture()?;
    let _settings = controller.key(Key::Function(2))?;
    let close = witness.wait_anchor(&app, "eternalist.settings.close", Duration::from_secs(5))?;
    let region = PixelRegion::anchor(&close);
    let focused = session.wait_changed_region(&before, region, 0.4, 45, Duration::from_secs(5))?;
    if let Some(artifacts) = harness.artifacts {
        focused.save_png(artifacts.join("instance-focused.png"))?;
    }
    let _dismiss = controller.key(Key::Escape)?;
    let _dismissed = witness.wait(&app, Duration::from_secs(5), "settings to close", |frame| {
        !frame.state.settings.open
    })?;

    let _close = session.close()?;
    app.wait_until(
        Duration::from_secs(5),
        "window to hide before tray reveal",
        || Ok(controller.find_windows(&window)?.is_empty()),
    )?;
    let _reveal = controller.click(&tray, 8, 8, Button::Primary)?;
    let restored = controller.wait_window_query(
        &app,
        WindowQuery::title_exact(TITLE),
        Duration::from_secs(5),
    )?;
    let restored_session = harness.testbed.x11_session(
        &app,
        WindowQuery::title_exact(TITLE),
        Duration::from_secs(2),
    )?;
    rendered(harness, &restored_session, "tray-restored.png")?;

    controller.focus(&restored)?;
    let _close = restored_session.close()?;
    app.wait_until(
        Duration::from_secs(5),
        "window to hide before tray quit",
        || {
            Ok(controller
                .find_windows(&WindowQuery::title_exact(TITLE))?
                .is_empty())
        },
    )?;
    let _menu = controller.click(&tray, 8, 8, Button::Secondary)?;
    let menu = controller.wait_window_query(
        &app,
        WindowQuery::title_exact(MENU),
        Duration::from_secs(5),
    )?;
    if let Some(artifacts) = harness.artifacts {
        controller
            .capture(&menu)?
            .save_png(artifacts.join("tray-menu.png"))?;
    }
    let _quit = controller.click(&menu, 52, 15, Button::Primary)?;
    let exit = app.wait(Duration::from_secs(5))?;
    demand(
        exit.success(),
        format!("tray quit failed: {}; {}", exit.result, exit.stderr),
    )?;
    app.terminate()?;
    manager.terminate()
}

fn relaunch(harness: &Harness<'_>) -> Result<()> {
    let secondary = harness.launch(false)?;
    let exit = secondary.wait(Duration::from_secs(5))?;
    demand(
        exit.success() && exit.stdout.is_empty() && exit.stderr.is_empty(),
        format!("secondary launch did not exit quietly: {exit:?}"),
    )
}

fn rendered(harness: &Harness<'_>, session: &X11Session<'_, '_>, artifact: &str) -> Result<()> {
    let first = session.capture()?;
    let frame = if visible(&first) {
        first
    } else {
        session.wait_changed(&first, 0.001, 2, Duration::from_secs(5))?
    };
    demand(
        visible(&frame),
        format!("{artifact}: revealed window without product pixels"),
    )?;
    if let Some(artifacts) = harness.artifacts {
        frame.save_png(artifacts.join(artifact))?;
    }
    Ok(())
}

fn visible(frame: &Frame) -> bool {
    let pixels = frame.rgba().as_chunks::<4>().0.iter();
    let total = pixels.len();
    let painted = pixels.filter(|pixel| pixel[..3] != [0, 0, 0]).count();
    painted > total / 4
}
