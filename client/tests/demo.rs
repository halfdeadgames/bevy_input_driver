//! Launches the `driver_demo` example and drives it. It needs a built example and a machine that
//! can create a window, so it is ignored by default.
//!
//! Run it by hand, with the path of the built example in `DRIVE_DEMO_BIN`:
//!
//! ```text
//! cargo build --example driver_demo
//! DRIVE_DEMO_BIN=<path to driver_demo> cargo test -p bevy_input_driver_client --test demo -- --ignored
//! ```

use std::time::Duration;

use bevy_input_driver_client::{Command, Driver, DriverError, Launch, Target};

#[test]
#[ignore = "needs the driver_demo binary named in DRIVE_DEMO_BIN and a window"]
fn drives_the_demo_example() -> Result<(), DriverError> {
    let binary = std::env::var("DRIVE_DEMO_BIN").map_err(|_| DriverError::Protocol {
        reason: "set DRIVE_DEMO_BIN to the path of the built driver_demo example".to_owned(),
    })?;
    let mut driver = Driver::launch(
        Launch::binary(binary)
            .offscreen()
            .seed(7)
            .startup_timeout(Duration::from_secs(60)),
    )?;
    driver.send(Command::WaitForFirstFrame)?;
    let score = driver.check("demo_score")?;
    println!("demo_score is {}", score.as_json());
    let shot = driver.screenshot()?;
    assert!(shot.path().exists());
    let [width, height] = shot.image_size().expect("the game reported the image size");
    assert!(width > 0 && height > 0, "image size {width} by {height}");
    let error = driver
        .send(Command::Click(Target::named("Nonexistent Button")))
        .expect_err("no such node");
    assert!(
        matches!(error, DriverError::CommandFailed { .. }),
        "{error}"
    );
    // The driver still works after a failed command.
    driver.check("demo_score")?;
    let exit = driver.quit()?;
    // The game exits with 1 because one command failed.
    assert_eq!(exit.and_then(|exit| exit.code()), Some(1));
    Ok(())
}

/// A panic while the test holds the driver must still stop the game. The test runs the driver
/// in a thread that panics, then checks that nothing listens on the game's port any more. A
/// closed port means the process is gone, because only the game listened on it.
#[test]
#[ignore = "needs the driver_demo binary named in DRIVE_DEMO_BIN and a window"]
fn a_panic_while_holding_the_driver_still_stops_the_game() {
    let binary = std::env::var("DRIVE_DEMO_BIN").expect("set DRIVE_DEMO_BIN");
    let (sender, receiver) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut driver = Driver::launch(
            Launch::binary(binary)
                .offscreen()
                .startup_timeout(Duration::from_secs(60)),
        )
        .expect("the demo starts");
        sender.send(driver.port()).expect("the test is listening");
        driver
            .send(Command::WaitForFirstFrame)
            .expect("the first frame");
        panic!("simulated test failure while the driver is alive");
    });
    let port = receiver.recv().expect("the thread sent the port");
    assert!(worker.join().is_err(), "the thread should have panicked");

    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if std::net::TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the game still listens on port {port} after the driver was dropped"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
