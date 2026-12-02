// `storage_task` takes every SD and USB peripheral, and embassy's task macro doesn't
// forward an `allow` to the function it generates
#![allow(clippy::too_many_arguments)]

use aligned::{A4, Aligned};
use block_device_driver::BlockDevice as RawBlockDevice;
use defmt::{Debug2Format, debug, error, info, warn};
use embassy_time::{Delay, Duration, Timer};
use esp_hal::{
    Async,
    peripherals::{GPIO19, GPIO20, GPIO40, GPIO41, GPIO42, SDHOST, USB_FS},
    sdmmc::{Config, SdHostController, Slot, SlotConfig},
};
use hadris_fat::r#async::FatVolume;
use sdio::{BlockDevice, sd::Card};
use static_cell::{ConstStaticCell, StaticCell};

use crate::firmware::{
    power::SdPower,
    storage::{
        cache::SectorCache,
        partition::{Partition, SECTOR_SIZE, SdPartition, find_fat_partition},
        service::{
            LifecycleCommand, MountedVolume, SdCard, SendSlot, ack_shutdown, ack_usb_drive,
            attach_sd_card, detach_sd_card, mark_unavailable, publish_mounted, signal_ready,
            take_mounted_for_usb_drive, teardown_for_shutdown, wait_lifecycle_command,
            wait_unavailable_shutdown, wait_usb_drive_shutdown,
        },
    },
    usb_mass_storage::{self, UsbMassStorageExit},
};

const TARGET_FREQUENCY_HZ: u32 = 40_000_000;

const MOUNT_ATTEMPTS: usize = 4;

const POWER_OFF_MS: u64 = 80;
const POWER_SETTLE_MS: u64 = 120;

const USB_RESTART_SETTLE_MS: u64 = 20;

static SD_CONTROLLER: StaticCell<SdHostController<'static>> = StaticCell::new();
/// Held in static internal DRAM so ESP32-S3 SDHOST IDMAC (which cannot DMA into
/// PSRAM) can transfer directly into the cache slots without moving a 4 KiB
/// buffer by value through `run_storage`'s async state machine and Core 1 stack.
static SECTOR_CACHE: ConstStaticCell<SectorCache> = ConstStaticCell::new(SectorCache::new());
static MOUNTED_VOLUME: StaticCell<MountedVolume> = StaticCell::new();

#[embassy_executor::task]
pub async fn storage_task(
    sdhost: SDHOST<'static>,
    clk: GPIO41<'static>,
    cmd: GPIO42<'static>,
    data0: GPIO40<'static>,
    mut sd_power: SdPower<'static>,
    usb_fs: USB_FS<'static>,
    usb_dp: GPIO20<'static>,
    usb_dm: GPIO19<'static>,
) {
    info!("storage service starting",);

    debug!("SDMMC configuration slot=1 clk_gpio=41 cmd_gpio=42 data0_gpio=40 enable_gpio=5",);

    let controller = match SdHostController::new(sdhost, Config::default()) {
        Ok(controller) => SD_CONTROLLER.init(controller),

        Err(error) => {
            error!("SDHOST initialization failed: {:?}", error,);

            serve_unavailable(&mut sd_power).await;

            return;
        }
    };

    let slot = match controller.slot::<1>(SlotConfig::default()) {
        Ok(slot) => slot
            .with_clk(clk)
            .with_cmd(cmd)
            .with_data0(data0)
            .into_async(),

        Err(error) => {
            error!("SD slot initialization failed: {:?}", error,);

            serve_unavailable(&mut sd_power).await;

            return;
        }
    };

    run_storage(slot, &mut sd_power, usb_fs, usb_dp, usb_dm).await;
}

async fn probe_card_and_partition(
    slot: &mut Slot<'static, 1, Async>,
    sd_power: &mut SdPower<'_>,
) -> Option<Partition> {
    for attempt in 1..=MOUNT_ATTEMPTS {
        info!("SD mount attempt {}/{}", attempt, MOUNT_ATTEMPTS);

        power_cycle_sd(sd_power).await;

        // Reconstruct BlockDevice per attempt so a failed sector-0 read does not
        // poison the next power-cycle with sticky transfer-error state.
        let mut card: BlockDevice<Card, _, _, SECTOR_SIZE> =
            match BlockDevice::new(&mut *slot, Delay, TARGET_FREQUENCY_HZ).await {
                Ok(card) => {
                    info!("SD card initialized at {} Hz", card.freq());
                    card
                }
                Err(error) => {
                    warn!("SD card initialization failed: {:?}", error);
                    continue;
                }
            };

        let mut sector_zero = [Aligned::<A4, _>([0u8; SECTOR_SIZE])];

        if let Err(error) = card.read(0, &mut sector_zero).await {
            warn!("SD sector 0 read failed: {:?}", error);
            continue;
        }

        debug!("SD sector 0 read succeeded");

        match card.size().await {
            Ok(size) => info!("SD capacity: {} bytes / {} MiB", size, size / 1024 / 1024),
            Err(error) => warn!("could not read SD capacity: {:?}", error),
        }

        let Some(partition) = find_fat_partition(&sector_zero[0]) else {
            warn!("no supported FAT partition found");
            continue;
        };

        info!(
            "FAT partition index={} type={:#04x} first_lba={} sectors={}",
            partition.index, partition.partition_type, partition.first_lba, partition.sectors,
        );

        return Some(partition);
    }

    None
}

async fn run_storage(
    mut slot: Slot<'static, 1, Async>,
    sd_power: &mut SdPower<'_>,
    usb_fs: USB_FS<'static>,
    usb_dp: GPIO20<'static>,
    usb_dm: GPIO19<'static>,
) {
    let Some(partition) = probe_card_and_partition(&mut slot, sd_power).await else {
        serve_unavailable(sd_power).await;
        return;
    };

    // Move the owned Slot into a `'static` BlockDevice so callers can access
    // the mounted FatVolume directly under the async STORAGE mutex without RPC copies.
    let card: SdCard = match BlockDevice::new(SendSlot::new(slot), Delay, TARGET_FREQUENCY_HZ).await {
        Ok(card) => card,
        Err(error) => {
            warn!("SD card re-acquire failed: {:?}", error);
            serve_unavailable(sd_power).await;
            return;
        }
    };

    let shared_card = attach_sd_card(card).await;
    let partition_device = SdPartition::new(
        shared_card,
        partition.first_lba,
        partition.sectors,
        SECTOR_CACHE.take(),
    );

    let filesystem = match FatVolume::open(partition_device).await {
        Ok(filesystem) => MOUNTED_VOLUME.init(filesystem),
        Err(error) => {
            warn!("FAT mount failed: {:?}", error);
            drop(detach_sd_card().await);
            serve_unavailable(sd_power).await;
            return;
        }
    };

    let volume = filesystem.volume_info();

    info!(
        "FAT filesystem mounted oem={} label={} type={}",
        volume.oem_name(),
        volume.volume_label(),
        volume.fs_type_str(),
    );

    // Publish the mounted volume under STORAGE and sleep until USB Drive or shutdown.
    publish_mounted(filesystem).await;

    match wait_lifecycle_command().await {
        LifecycleCommand::Shutdown => {
            // Drop FatVolume, SdPartition, and SdCard before removing card power.
            teardown_for_shutdown().await;

            sd_power.disable();
            info!("storage shut down; SD power off");

            ack_shutdown();
            hold_forever().await;
        }

        LifecycleCommand::EnterUsbDrive => {
            signal_ready(false);

            let Some(mut card) = take_mounted_for_usb_drive().await else {
                mark_unavailable().await;
                ack_usb_drive(false);
                serve_unavailable(sd_power).await;
                return;
            };

            let sector_count = match usb_sector_count(&mut card).await {
                Some(sector_count) => sector_count,
                None => {
                    error!("USB drive cannot determine raw SD capacity");

                    mark_unavailable().await;
                    ack_usb_drive(false);
                    drop(card);
                    serve_unavailable(sd_power).await;
                    return;
                }
            };

            info!(
                "FAT filesystem detached, starting USB drive sectors={}",
                sector_count
            );

            // From this point until USB MSC exits, filesystem calls return Unavailable
            // and the raw card stays exclusively owned by this task.
            ack_usb_drive(true);

            let exit = usb_mass_storage::run(
                &mut card,
                sector_count,
                usb_fs,
                usb_dp,
                usb_dm,
                wait_usb_drive_shutdown(),
            )
            .await;

            match exit {
                UsbMassStorageExit::Shutdown => {
                    drop(card);
                    sd_power.disable();

                    info!("USB drive stopped for system shutdown");
                    ack_shutdown();
                    hold_forever().await;
                }
                UsbMassStorageExit::Ejected
                | UsbMassStorageExit::Disconnected
                | UsbMassStorageExit::HostTimeout
                | UsbMassStorageExit::IoError => {
                    let reason = match exit {
                        UsbMassStorageExit::Ejected => "ejected",
                        UsbMassStorageExit::Disconnected => "disconnected",
                        UsbMassStorageExit::HostTimeout => "host-timeout",
                        UsbMassStorageExit::IoError => "io-error",
                        UsbMassStorageExit::Shutdown => unreachable!(),
                    };

                    // The host has completed START STOP UNIT with LOEJ.
                    // USB has already been disabled by `usb_mass_storage`.
                    //
                    // Rebooting is simpler and safer than trying to rebuild every
                    // app-side storage/reader handle in place.
                    drop(card);
                    sd_power.disable();

                    info!("USB drive ended, reason={}, restarting", reason);

                    Timer::after(Duration::from_millis(USB_RESTART_SETTLE_MS)).await;
                    esp_hal::system::software_reset();
                }
            }
        }
    }
}

async fn serve_unavailable(sd_power: &mut SdPower<'_>) {
    sd_power.disable();

    error!("storage unavailable",);

    // GPIO5 remains disabled for the entire unavailable service lifetime.
    wait_unavailable_shutdown().await;

    sd_power.disable();
    ack_shutdown();

    hold_forever().await;
}

async fn power_cycle_sd(sd_power: &mut SdPower<'_>) {
    sd_power.disable();
    Timer::after(Duration::from_millis(POWER_OFF_MS)).await;

    sd_power.enable();
    Timer::after(Duration::from_millis(POWER_SETTLE_MS)).await;
}

async fn hold_forever() {
    loop {
        core::future::pending::<()>().await;
    }
}

async fn usb_sector_count<D>(card: &mut D) -> Option<u32>
where
    D: RawBlockDevice<SECTOR_SIZE>,
{
    let size = match card.size().await {
        Ok(size) => size,

        Err(error) => {
            warn!(
                "USB Drive SD capacity read failed: {}",
                Debug2Format(&error),
            );

            return None;
        }
    };

    if size == 0 || size % SECTOR_SIZE as u64 != 0 {
        warn!("USB Drive invalid SD size={}", size);
        return None;
    }

    let sectors = size / SECTOR_SIZE as u64;

    match u32::try_from(sectors) {
        Ok(sectors) if sectors != 0 => Some(sectors),
        _ => {
            warn!("USB Drive SD sector count out of range={}", sectors);
            None
        }
    }
}
