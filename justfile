set shell := ["bash", "-cu"]

firmware_package := "inkpaper-x4-pro"
simulator_package := "inkpaper-simulator"
x4_pro_target := "xtensa-esp32s3-none-elf"

firmware_elf := "target/" + x4_pro_target + "/firmware/" + firmware_package
profiling_elf := "target/" + x4_pro_target + "/profiling/" + firmware_package

default:
    @just --list

test: ui-features
    cargo nextest run
    cargo nextest run -p inkpaper-ui --all-features
    # without alloc, the unit tests run against fixed storage
    cargo nextest run -p inkpaper-ui

# builds inkpaper-ui in the feature sets its users enable. Tests always enable hinting
# through dev-dependencies, so the library is checked on its own too
ui-features:
    cargo check -p inkpaper-ui --lib --no-default-features
    cargo check -p inkpaper-ui --lib --no-default-features --features embedded-graphics
    cargo check -p inkpaper-ui --lib --no-default-features --features alloc,metrics
    cargo check -p inkpaper-ui --tests --examples --benches --no-default-features
    cargo check -p inkpaper-ui --tests --examples --benches --all-features

sim:
    cargo run -p {{simulator_package}}

sim-trace output="target/perf/sim.pftrace":
    cargo run -p {{simulator_package}} -- --trace "{{output}}"
    cargo xtask trace "{{output}}" --open

x4-run:
    cargo +inkpaper-esp run -p {{firmware_package}} --target {{x4_pro_target}} --profile firmware

x4-flash:
    cargo +inkpaper-esp build -p {{firmware_package}} --target {{x4_pro_target}} --profile firmware
    probe-rs download --chip esp32s3 {{firmware_elf}} --preverify --start

x4-control:
    cargo +inkpaper-esp build -p {{firmware_package}} \
        --target {{x4_pro_target}} \
        --profile profiling \
        --features trace,control
    probe-rs run \
        --chip=esp32s3 \
        --preverify \
        --always-print-stacktrace \
        --log-format '{t:dimmed} {L:severity:bold} {s:werror}\n\t{fff:dimmed}:{l:dimmed}' \
        "{{profiling_elf}}"

x4-trace output="target/perf/latest.trace":
    mkdir -p target/perf/trace-history
    if [[ -f "{{output}}" ]]; then \
        stamp="$(date '+%Y%m%d-%H%M%S')"; \
        archive="target/perf/trace-history/trace-${stamp}.trace"; \
        suffix=1; \
        while [[ -e "${archive}" ]]; do \
            archive="target/perf/trace-history/trace-${stamp}-${suffix}.trace"; \
            suffix=$((suffix + 1)); \
        done; \
        mv "{{output}}" "${archive}"; \
        echo "archived trace: ${archive}"; \
    fi
    cargo +inkpaper-esp build -p {{firmware_package}} \
        --target {{x4_pro_target}} \
        --profile profiling \
        --features trace
    probe-rs run \
        --chip=esp32s3 \
        --preverify \
        --always-print-stacktrace \
        --target-output-file "rtt:trace={{output}}" \
        --log-format '{t:dimmed} {L:severity:bold} {s:werror}\n\t{fff:dimmed}:{l:dimmed}' \
        "{{profiling_elf}}"

x4-trace-report trace="target/perf/latest.trace":
    cargo xtask trace "{{trace}}"

x4-trace-open trace="target/perf/latest.trace":
    cargo xtask trace "{{trace}}" --open

x4-bench scenario="tools/xtask/scenarios/settings_roundtrip.toml" *args="":
    cargo xtask bench "{{scenario}}" {{args}}

x4-glyph-profile output="target/perf/glyph-profile.log":
    mkdir -p target/perf
    cargo +inkpaper-esp run -p {{firmware_package}} \
        --target {{x4_pro_target}} \
        --profile firmware \
        --features glyph-profile 2>&1 | tee "{{output}}"
