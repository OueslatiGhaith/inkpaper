use core::{
    future::Future,
    pin::{Pin, pin},
};

use defmt::{debug, error, info, warn};
use embassy_executor::Spawner;
use embassy_futures::select::{Either, select, select_array};
use embassy_time::{Delay as AsyncDelay, Duration, Timer};
use epd_bus::SpiEpdBus;
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    dma_rx_buffer, dma_tx_buffer,
    gpio::{Input, InputConfig, Pull},
    i2c::master::{Config as I2cConfig, I2c},
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    system::Stack,
    time::Rate,
    timer::timg::TimerGroup,
};
use inkpaper_app::{
    AppInputEvent, AppService, BatteryStatus as AppBatteryStatus, ClockStatus as AppClockStatus,
    InkPaperApp, UsbDriveConnection as AppUsbDriveConnection,
};
use inkpaper_ui::prelude::*;
use static_cell::{ConstStaticCell, StaticCell};
use xteink_display_probe::{Verdict, detect_x4_controller};

use crate::firmware::{
    auto_sleep::AutoSleep,
    battery::{BATTERY_UPDATES, BatteryReading, battery_task},
    buttons::{Buttons, button_task},
    display::{X4Panel, power::DisplayPowerManager},
    framebuffer::FramebufferStorage,
    frontlight::Frontlight,
    input::{
        Button, ButtonEdge, INPUT_EVENTS, InputEvent, POWER_BUTTON_EVENTS, PowerButtonEvent,
        TouchEvent,
    },
    platform::X4Platform,
    power::PowerRails,
    power_button::power_button_task,
    presenter::{Presenter, UiRuntime},
    probe::ProbePins,
    rtc::{RTC_UPDATES, RtcState, rtc_task},
    sleep_pins::release_display_reset_hold,
    suspend::SuspendContext,
    touch::{TOUCH_INIT_OK, TOUCH_RAIL_READY, touch_task},
    usb_mass_storage::{USB_HOST_UPDATES, UsbHostState},
    wifi::{WIFI_EVENTS, WifiEvent, wifi_task},
};

mod auto_sleep;
mod battery;
mod buttons;
#[cfg(feature = "control")]
mod control;
mod display;
mod framebuffer;
mod frontlight;
#[cfg(feature = "glyph-profile")]
mod glyph_profile;
mod i2c_bus;
mod input;
mod platform;
mod power;
mod power_button;
mod presenter;
mod probe;
mod refresh_policy;
mod rpc;
mod rtc;
mod sleep_pins;
mod storage;
mod suspend;
mod touch;
#[cfg(feature = "trace")]
mod trace_rtt;
mod usb_mass_storage;
mod wifi;

esp_bootloader_esp_idf::esp_app_desc!();

/// How long boot waits for the RTC's first reading. It takes a millisecond or
/// two over I2C.
const RTC_BOOT_WAIT_MS: u64 = 100;

static FRAMEBUFFER: StaticCell<FramebufferStorage> = StaticCell::new();
static UI_RUNTIME: StaticCell<UiRuntime> = StaticCell::new();
static APP_CORE_STACK: ConstStaticCell<Stack<12288>> = ConstStaticCell::new(Stack::new());
static APP_CORE_EXECUTOR: StaticCell<esp_rtos::embassy::Executor> = StaticCell::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputAction {
    Continue,
    ForceRefresh,
    Sleep,
}

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    #[cfg(not(feature = "trace"))]
    rtt_target::rtt_init_defmt!();

    #[cfg(feature = "trace")]
    let trace_rtt_channel = {
        let channels = rtt_target::rtt_init! {
            up: {
                0: {
                    size: 1024,
                    mode: rtt_target::ChannelMode::NoBlockSkip,
                    name: "defmt"
                }
                1: {
                    size: 12288,
                    mode: rtt_target::ChannelMode::NoBlockSkip,
                    name: "trace"
                }
            }
        };
        rtt_target::set_defmt_channel(channels.up.0);
        channels.up.1
    };

    info!("InkPaper X4 Pro boot");

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    #[cfg(feature = "trace")]
    trace_rtt::init(trace_rtt_channel);

    esp_alloc::psram_allocator!(peripherals.PSRAM, esp_hal::psram);
    // the WiFi driver allocates from internal RAM only. Registered after PSRAM,
    // these regions stay free for it while ordinary allocations land in PSRAM
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 36 * 1024);
    info!("heap allocators initialized");

    // establish the board's safe rail state before doing anything else
    let (mut rails, sd_power) =
        PowerRails::new(peripherals.GPIO1, peripherals.GPIO2, peripherals.GPIO5);

    #[cfg(feature = "glyph-profile")]
    glyph_profile::run();

    let timer_group = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timer_group.timer0, peripherals.FROM_CPU_INTR0);

    let frontlight = Frontlight::new(peripherals.LEDC, peripherals.GPIO8, peripherals.GPIO9);

    // Run latency-sensitive input, I2C sensors, SD mount, and USB Mass Storage on
    // Core 1 so synchronous UI layout/decoding/rasterization on Core 0 cannot stall
    // button debouncing, power-button timing, touch polling, or USB packets.
    let buttons = Buttons::new(
        Input::new(
            peripherals.GPIO0,
            InputConfig::default().with_pull(Pull::Up),
        ),
        Input::new(
            peripherals.GPIO7,
            InputConfig::default().with_pull(Pull::Up),
        ),
    );
    let gpio3 = peripherals.GPIO3;
    let lpwr = peripherals.LPWR;
    let sdhost = peripherals.SDHOST;
    let sd_clk = peripherals.GPIO41;
    let sd_cmd = peripherals.GPIO42;
    let sd_d0 = peripherals.GPIO40;
    let usb_fs = peripherals.USB_FS;
    let usb_dp = peripherals.GPIO20;
    let usb_dm = peripherals.GPIO19;
    #[cfg(feature = "control")]
    let usb_device = peripherals.USB_DEVICE;
    let i2c0 = peripherals.I2C0;
    let i2c_sda = peripherals.GPIO39;
    let i2c_scl = peripherals.GPIO38;
    let touch_rst = peripherals.GPIO4;
    let touch_int = peripherals.GPIO10;
    let charge_stat = peripherals.GPIO21;

    esp_rtos::start_second_core(
        peripherals.CPU_CTRL,
        peripherals.FROM_CPU_INTR1,
        APP_CORE_STACK.take(),
        move || {
            let i2c = I2c::new(
                i2c0,
                I2cConfig::default().with_frequency(Rate::from_khz(400)),
            )
            .unwrap()
            .with_sda(i2c_sda)
            .with_scl(i2c_scl)
            .into_async();
            let shared_i2c = i2c_bus::init(i2c);

            let executor = APP_CORE_EXECUTOR.init(esp_rtos::embassy::Executor::new());
            executor.run(|core1_spawner| {
                core1_spawner.spawn(button_task(buttons).unwrap());
                core1_spawner.spawn(power_button_task(gpio3, lpwr).unwrap());
                core1_spawner.spawn(
                    storage::storage_task(
                        sdhost, sd_clk, sd_cmd, sd_d0, sd_power, usb_fs, usb_dp, usb_dm,
                    )
                    .unwrap(),
                );
                core1_spawner.spawn(rtc_task(i2c_bus::device(shared_i2c)).unwrap());
                core1_spawner.spawn(
                    touch_task(i2c_bus::device(shared_i2c), touch_rst, touch_int).unwrap(),
                );
                core1_spawner
                    .spawn(battery_task(i2c_bus::device(shared_i2c), charge_stat).unwrap());
                #[cfg(feature = "control")]
                core1_spawner.spawn(control::control_task(usb_device).unwrap());
            });
        },
    );

    let mut delay = AsyncDelay;

    info!("probing display controller...");

    let mut probe_io = ProbePins::new(
        peripherals.GPIO12,
        peripherals.GPIO11,
        peripherals.GPIO13,
        peripherals.GPIO18,
        peripherals.GPIO14,
    );

    // if this boot followed deep sleep, GPIO14 is still held HIGH
    // ProbePins has now configured the new active GPIO state to output HIGH, so it is
    // safe to release that previous RTC hold
    release_display_reset_hold();

    let detection = detect_x4_controller(&mut probe_io, &mut delay)
        .await
        .unwrap();

    info!(
        "display probe controller={} verdict={}",
        detection.controller, detection.verdict,
    );
    debug!(
        "display probe version={} flags={:#04x} mtp_read={}",
        detection.diagnostics.version.bytes(),
        detection.diagnostics.flags.raw(),
        detection.diagnostics.mtp.is_some(),
    );

    // an inconclusive result means something on the desplay bus responded, but not
    // consistently enough to identify it safely. Do not send an SSD1677 initialization
    // sequence to potential UC silicon
    if detection.verdict == Verdict::Inconclusive {
        error!("display probe inconclusive, refusing to drive panel");
        stay_alive().await;
    }

    // the probe has finished using the display pins
    let (sclk, mosi, cs, dc, reset) = probe_io.into_parts();
    // Static internal-SRAM bounce buffer for non-DMA-accessible sources (e.g.
    // flash .rodata LUTs / white padding); PSRAM/DRAM frame slices DMA in place.
    // Small command/register writes stay on the hardware FIFO below the threshold.
    let dma_rx_buf = dma_rx_buffer!(16).unwrap();
    let dma_tx_buf = dma_tx_buffer!(4096).unwrap();
    let spi = Spi::new(
        peripherals.SPI2,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(10))
            .with_mode(Mode::_0)
            .with_min_async_transfer_size(64),
    )
    .unwrap()
    .with_sck(sclk.into_peripheral_output())
    .with_mosi(mosi.into_peripheral_output())
    .with_dma(peripherals.DMA_CH0)
    .with_buffers(dma_rx_buf, dma_tx_buf)
    .into_async();

    let busy = Input::new(peripherals.GPIO6, InputConfig::default());
    let mut bus = SpiEpdBus::new(spi, cs, dc, reset, busy).unwrap();

    let mut panel = X4Panel::new(detection.controller);

    info!("initializing display...");
    panel.initialize(&mut bus, &mut delay).await.unwrap();
    info!("display initialized");

    let frame = FRAMEBUFFER.init_with(FramebufferStorage::white);

    let runtime = UI_RUNTIME.init_with(|| UiRuntime::new(Pool::global()));
    // render only the entities that changed, and refresh only what they painted
    runtime.set_partial_rebuilds(true);

    InkPaperApp::register_resources(runtime).unwrap();
    let app = runtime.create_root(InkPaperApp::new).unwrap();

    // Storage and RTC initialization have been running concurrently on Core 1.
    // Wait only when AppService is about to load persisted app state.
    let storage_ready = storage::wait_ready().await;
    info!("storage ready: {}", storage_ready);

    // The app reads the time before its first work, to tell how long the
    // device slept before reopening the book read then. The RTC task on Core 1
    // answers its first poll at once; a clock that doesn't answer leaves the time unknown.
    if let Either::First(state) = select(
        RTC_UPDATES.wait(),
        Timer::after(Duration::from_millis(RTC_BOOT_WAIT_MS)),
    )
    .await
    {
        apply_rtc_state(runtime, app, state);
    }

    let mut app_service = AppService::new(X4Platform::new(frontlight));
    if app_service.service_pending(runtime, app).await.is_err() {
        warn!("failed to service initial app work");
    }

    let mut presenter = Presenter::default();
    let mut display_power = DisplayPowerManager::default();

    display_power
        .prepare(&mut panel, &mut bus, &mut delay)
        .await
        .unwrap();

    debug!("building UI frame...");
    let update = presenter.render_initial(runtime, frame);
    let damage = update.physical_damage();
    debug!(
        "UI update frame={} refresh={:?} damage_tone={:?} presentation={:?} x={} y={} width={} height={}",
        update.frame_id(),
        update.refresh(),
        update.eink_report().tone(),
        update.presentation(),
        damage.x,
        damage.y,
        damage.width,
        damage.height,
    );

    info!("presenting initial frame...");
    display_power
        .present_initial(&mut panel, &mut bus, &mut delay, frame, update)
        .await
        .unwrap();
    info!("initial display complete");
    inkpaper_trace::flush();

    if runtime
        .update(app, |app, cx| app.request_frontlight_apply(cx))
        .is_err()
    {
        warn!("failed to request initial frontlight state");
    }

    if app_service.service_pending(runtime, app).await.is_err() {
        warn!("failed to apply initial frontlight state");
    }

    // Touch power-up.
    // GPIO2 is active-low. Give the GT911 rail time to settle before letting
    // Core 1's touch task run its address-select reset sequence.
    debug!("powering GT911...");
    rails.enable_touch();
    Timer::after(Duration::from_millis(50)).await;

    TOUCH_RAIL_READY.signal(());
    if !TOUCH_INIT_OK.wait().await {
        rails.disable_touch();
    }

    info!("shared I2C services running on Core 1");

    // clock syncs write through the RTC task, so it starts after it
    spawner.spawn(wifi_task(peripherals.WIFI).unwrap());

    let mut auto_sleep = AutoSleep::new();

    loop {
        inkpaper_trace::flush();
        let mut action = InputAction::Continue;
        let deferred = app_service.has_deferred_work();

        match next_wake(&display_power, &auto_sleep, deferred).await {
            Wake::PowerButton(event) => {
                auto_sleep.reset();
                action = match event {
                    PowerButtonEvent::LongPress => InputAction::Sleep,
                    PowerButtonEvent::ShortPress => InputAction::ForceRefresh,
                };
            }
            Wake::Input(event) => {
                auto_sleep.reset();

                action = handle_input_event(runtime, app, event);
                // combine events accumulated while the e-ink panel was busy.
                while action == InputAction::Continue
                    && runtime.invalidation() != Invalidation::Rebuild
                {
                    let Ok(event) = INPUT_EVENTS.try_receive() else {
                        break;
                    };
                    action = handle_input_event(runtime, app, event);
                }
            }
            Wake::Battery(reading) => apply_battery_reading(runtime, app, reading),
            Wake::Rtc(state) => apply_rtc_state(runtime, app, state),
            Wake::DisplayIdle => {
                display_power
                    .handle_idle_timeout(&mut panel, &mut bus, &mut delay)
                    .await
                    .unwrap();

                continue;
            }
            Wake::UsbHost(state) => apply_usb_host_state(runtime, app, state),
            Wake::AutoSleep => {
                // re-arm first, so a blocked auto-sleep waits another full timeout
                auto_sleep.reset();

                match runtime.update(app, |app, _| app.allows_auto_sleep()) {
                    Ok(true) => {
                        info!("auto-sleep after inactivity");

                        action = InputAction::Sleep;
                    }
                    Ok(false) => continue,
                    Err(_) => {
                        warn!("failed to query auto-sleep state");

                        continue;
                    }
                }
            }
            Wake::Wifi(event) => apply_wifi_event(runtime, app, event),
            Wake::DeferredWork => {}
            #[cfg(feature = "control")]
            Wake::Control(request) => {
                auto_sleep.reset();
                control::handle_request(request, runtime, app, &presenter, frame);
                continue;
            }
        }

        if action == InputAction::Sleep {
            suspend::enter(SuspendContext {
                runtime,
                app,
                app_service: &mut app_service,
                presenter: &mut presenter,
                display_power: &mut display_power,
                panel: &mut panel,
                bus: &mut bus,
                delay: &mut delay,
                frame,
                rails: &mut rails,
            })
            .await;
        }

        if action == InputAction::ForceRefresh {
            info!("display: manual full refresh requested");

            match runtime.update(app, |_, cx| cx.notify()) {
                Ok(()) => presenter.request_full_refresh(),
                Err(_) => warn!("failed to invalidate UI for manual full refresh"),
            }
        }

        if !runtime.render_invalidation().is_none() {
            display_power
                .prepare(&mut panel, &mut bus, &mut delay)
                .await
                .unwrap();
        }

        if app_service.service_pending(runtime, app).await.is_err() {
            warn!("failed to service app work");
        }

        // app-service work can itself create an invalidation, and it may also have
        // provided enough time for a previously-busy PowerOff to finish.
        //
        // prepare_present() is idempotent, so trying again is cheap.
        if !runtime.render_invalidation().is_none() {
            display_power
                .prepare(&mut panel, &mut bus, &mut delay)
                .await
                .unwrap();
        }

        let Some(update) = presenter.render_pending(runtime, frame, panel.capabilities()) else {
            continue;
        };

        let damage = update.physical_damage();
        debug!(
            "UI update frame={} refresh={:?} x={} y={} width={} height={}",
            update.frame_id(),
            update.refresh(),
            damage.x,
            damage.y,
            damage.width,
            damage.height,
        );

        display_power
            .present(&mut panel, &mut bus, &mut delay, frame, update)
            .await
            .unwrap();
    }
}

async fn stay_alive() -> ! {
    loop {
        core::future::pending::<()>().await;
    }
}

/// What woke the main loop.
enum Wake {
    PowerButton(PowerButtonEvent),
    Input(InputEvent),
    Battery(BatteryReading),
    Rtc(RtcState),
    DisplayIdle,
    UsbHost(UsbHostState),
    AutoSleep,
    Wifi(WifiEvent),
    DeferredWork,
    #[cfg(feature = "control")]
    Control(control::ControlRequest),
}

/// Waits for the next thing the main loop handles.
///
/// Sources are polled in order, so power button and input win when several are
/// ready. The losers are dropped, which is safe: the update signals keep their
/// stored value, and the channels keep queued events.
async fn next_wake(
    display_power: &DisplayPowerManager,
    auto_sleep: &AutoSleep,
    deferred: bool,
) -> Wake {
    let wakes: [Pin<&mut dyn Future<Output = Wake>>; 9] = [
        pin!(async { Wake::PowerButton(POWER_BUTTON_EVENTS.wait().await) }),
        pin!(async { Wake::Input(INPUT_EVENTS.receive().await) }),
        pin!(async { Wake::Battery(BATTERY_UPDATES.wait().await) }),
        pin!(async { Wake::Rtc(RTC_UPDATES.wait().await) }),
        pin!(async {
            display_power.wait_idle_timeout().await;
            Wake::DisplayIdle
        }),
        pin!(async { Wake::UsbHost(USB_HOST_UPDATES.wait().await) }),
        pin!(async {
            auto_sleep.wait().await;
            Wake::AutoSleep
        }),
        pin!(async { Wake::Wifi(WIFI_EVENTS.receive().await) }),
        pin!(async {
            deferred_work(deferred).await;
            Wake::DeferredWork
        }),
    ];

    #[cfg(not(feature = "control"))]
    {
        select_array(wakes).await.0
    }

    #[cfg(feature = "control")]
    {
        // Normal hardware/app wakes are polled first so queued inputs and deferred
        // work finish before any control inspection (`wait-idle`, `screenshot`, etc.).
        match select(select_array(wakes), control::next_request()).await {
            Either::First((wake, _)) => wake,
            Either::Second(request) => Wake::Control(request),
        }
    }
}

/// Ready at once when the app service put work off until a frame showed it,
/// so it goes on without waiting for input.
async fn deferred_work(deferred: bool) {
    if !deferred {
        core::future::pending::<()>().await;
    }
}

fn dispatch_app_input(runtime: &mut UiRuntime, app: Entity<InkPaperApp>, event: AppInputEvent) {
    if inkpaper_app::dispatch_input(runtime, app, event).is_err() {
        warn!("failed to dispatch application input");
    }
}

fn handle_input_event(
    runtime: &mut UiRuntime,
    app: Entity<InkPaperApp>,
    event: InputEvent,
) -> InputAction {
    match event {
        InputEvent::Button(event)
            if event.button() == Button::Left && event.edge() == ButtonEdge::Pressed =>
        {
            dispatch_app_input(runtime, app, AppInputEvent::Previous);

            InputAction::Continue
        }

        InputEvent::Button(event)
            if event.button() == Button::Right && event.edge() == ButtonEdge::Pressed =>
        {
            dispatch_app_input(runtime, app, AppInputEvent::Next);

            InputAction::Continue
        }

        InputEvent::Touch(TouchEvent::Pointer(event)) => {
            dispatch_app_input(runtime, app, event);

            InputAction::Continue
        }

        InputEvent::Touch(TouchEvent::HomeTap) => {
            dispatch_app_input(runtime, app, AppInputEvent::Home);

            InputAction::Continue
        }

        _ => InputAction::Continue,
    }
}

fn apply_battery_reading(
    runtime: &mut UiRuntime,
    app: Entity<InkPaperApp>,
    reading: BatteryReading,
) {
    debug!(
        "battery update percent={} millivolts={} charging={}",
        reading.percent(),
        reading.millivolts(),
        reading.charging(),
    );

    let Some(status) =
        AppBatteryStatus::new(reading.percent(), reading.millivolts(), reading.charging())
    else {
        warn!("ignoring invalid battery percentage {}", reading.percent());
        return;
    };

    if runtime
        .update(app, move |app, cx| app.apply_battery_status(status, cx))
        .is_err()
    {
        warn!("failed to apply battery status to app");
    }
}

fn apply_rtc_state(runtime: &mut UiRuntime, app: Entity<InkPaperApp>, state: RtcState) {
    let clock = match state {
        RtcState::Invalid => {
            debug!("rtc update invalid");
            None
        }
        RtcState::Valid(datetime) => {
            debug!(
                "rtc update hour={} minute={}",
                datetime.hour(),
                datetime.minute(),
            );

            let clock = AppClockStatus::new(
                datetime.year(),
                datetime.month(),
                datetime.day(),
                datetime.hour(),
                datetime.minute(),
            );

            if clock.is_none() {
                warn!("RTC produced an invalid application datetime");
            }

            clock
        }
    };

    if runtime
        .update(app, move |app, cx| app.apply_clock_status(clock, cx))
        .is_err()
    {
        warn!("failed to apply RTC status to app");
    }
}

fn apply_wifi_event(runtime: &mut UiRuntime, app: Entity<InkPaperApp>, event: WifiEvent) {
    let applied = runtime.update(app, move |app, cx| match event {
        WifiEvent::Scanned(result) => app.apply_wifi_scan_result(result, cx),
        WifiEvent::ClockSynced { joined, result } => {
            app.apply_clock_sync_result(joined.as_deref(), result, cx)
        }
        WifiEvent::Joined(token, result) => app.apply_wifi_join_result(token, result, cx),
    });

    if applied.is_err() {
        warn!("failed to apply WiFi result to app");
    }
}

fn apply_usb_host_state(runtime: &mut UiRuntime, app: Entity<InkPaperApp>, state: UsbHostState) {
    let connection = match state {
        UsbHostState::WaitingForHost => AppUsbDriveConnection::WaitingForHost,
        UsbHostState::Connected => AppUsbDriveConnection::Connected,
    };

    if runtime
        .update(app, move |app, cx| {
            app.apply_usb_drive_connection(connection, cx);
        })
        .is_err()
    {
        warn!("failed to apply USB host state to app");
    }
}
