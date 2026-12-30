// Test fixture for the native `cdylib` loader (rust-exthost task 35): a hand-written stand-in
// for an SDK-built native guest, exporting the `rscode_extension_v1` descriptor of design §8.3.
// The build id is injected at compile time (`-DFIXTURE_BUILD_ID=...`) so the test can build one
// artifact that matches the host lock and one that mismatches.

#include <stdint.h>

typedef struct HostVTable {
    int32_t (*output_append)(const char *channel, const char *text);
    int32_t (*window_set_status_bar_message)(const char *text);
} HostVTable;

typedef struct RscodeExtensionDescriptor {
    uint32_t abi_version;
    uint8_t build_id[32];
    int32_t (*activate)(const HostVTable *vtable);
    void (*deactivate)(void);
} RscodeExtensionDescriptor;

#ifndef FIXTURE_BUILD_ID
#define FIXTURE_BUILD_ID "rscode-native-vtable-v0.1.0"
#endif

static int g_activations = 0;
static int g_deactivations = 0;
static int g_vtable_seen = 0;

static int32_t fixture_activate(const HostVTable *vtable) {
    g_activations++;
    if (vtable != 0) {
        g_vtable_seen = 1;
    }
    return 0;
}

static void fixture_deactivate(void) {
    g_deactivations++;
}

// The descriptor is exported as a getter rather than a bare static so the loader resolves a
// function symbol — the same shape the Rust SDK emits (task 37), and the only shape `dlsym`
// guarantees across platforms.
__attribute__((visibility("default")))
const RscodeExtensionDescriptor *rscode_extension_v1(void) {
    static const RscodeExtensionDescriptor descriptor = {
        0, // abi_version
        FIXTURE_BUILD_ID,
        fixture_activate,
        fixture_deactivate,
    };
    return &descriptor;
}

__attribute__((visibility("default")))
int fixture_activation_count(void) {
    return g_activations;
}

__attribute__((visibility("default")))
int fixture_deactivation_count(void) {
    return g_deactivations;
}

__attribute__((visibility("default")))
int fixture_vtable_seen(void) {
    return g_vtable_seen;
}
