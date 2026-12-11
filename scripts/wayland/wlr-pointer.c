/*
 * Minimal zwlr_virtual_pointer_v1 client for headless GUI tests.
 *
 * labwc (wlroots) exposes zwlr_virtual_pointer_v1, but no packaged CLI uses
 * it. This helper injects absolute pointer motion, clicks and drags into a
 * private headless session; it must never be pointed at the user's desktop.
 *
 * Build (done on demand by scripts/gui-smoke-labwc.sh):
 *   wayland-scanner client-header wlr-virtual-pointer-unstable-v1.xml \
 *       wlr-virtual-pointer-client.h
 *   wayland-scanner private-code wlr-virtual-pointer-unstable-v1.xml \
 *       wlr-virtual-pointer-protocol.c
 *   cc -O2 -Wall -Wextra -I. -o wlr-pointer wlr-pointer.c \
 *       wlr-virtual-pointer-protocol.c $(pkg-config --cflags --libs wayland-client)
 *
 * Usage:
 *   wlr-pointer [--width W] [--height H] <command>...
 *
 * Commands, executed in order:
 *   move X Y                 absolute pointer motion
 *   click X Y                move, press and release the left button
 *   drag X1 Y1 X2 Y2         press at one point, drag, release at another
 *   down [BUTTON]            press a button (default BTN_LEFT)
 *   up [BUTTON]              release a button (default BTN_LEFT)
 */

#define _POSIX_C_SOURCE 200809L

#include <linux/input-event-codes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <wayland-client.h>

#include "wlr-virtual-pointer-client.h"

static struct zwlr_virtual_pointer_manager_v1 *manager;
static struct zwlr_virtual_pointer_v1 *pointer;
static uint32_t pointer_version;
static uint32_t width = 1280;
static uint32_t height = 720;

static void on_global(void *data, struct wl_registry *registry, uint32_t name,
                      const char *interface, uint32_t version)
{
    (void)data;
    if (strcmp(interface, zwlr_virtual_pointer_manager_v1_interface.name) != 0)
        return;

    pointer_version = version < 2 ? version : 2;
    manager = wl_registry_bind(registry, name,
                               &zwlr_virtual_pointer_manager_v1_interface,
                               pointer_version);
}

static void on_global_remove(void *data, struct wl_registry *registry,
                             uint32_t name)
{
    (void)data;
    (void)registry;
    (void)name;
}

static const struct wl_registry_listener registry_listener = {
    .global = on_global,
    .global_remove = on_global_remove,
};

static uint32_t now_ms(void)
{
    struct timespec ts;

    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint32_t)(ts.tv_sec * 1000 + ts.tv_nsec / 1000000);
}

static void sleep_ms(unsigned int ms)
{
    struct timespec ts = {
        .tv_sec = (time_t)(ms / 1000),
        .tv_nsec = (long)(ms % 1000) * 1000000,
    };

    nanosleep(&ts, NULL);
}

/* frame was added in version 2; version 1 servers commit implicitly. */
static void frame(void)
{
    if (pointer_version >= 2)
        zwlr_virtual_pointer_v1_frame(pointer);
}

static void move_to(struct wl_display *display, uint32_t x, uint32_t y)
{
    zwlr_virtual_pointer_v1_motion_absolute(pointer, now_ms(), x, y, width,
                                            height);
    frame();
    wl_display_roundtrip(display);
}

static void button(struct wl_display *display, uint32_t code, uint32_t state)
{
    zwlr_virtual_pointer_v1_button(pointer, now_ms(), code, state);
    frame();
    wl_display_roundtrip(display);
}

static void click_at(struct wl_display *display, uint32_t x, uint32_t y)
{
    move_to(display, x, y);
    sleep_ms(80);
    button(display, BTN_LEFT, WL_POINTER_BUTTON_STATE_PRESSED);
    sleep_ms(60);
    button(display, BTN_LEFT, WL_POINTER_BUTTON_STATE_RELEASED);
    sleep_ms(120);
}

static void drag_between(struct wl_display *display, uint32_t x1, uint32_t y1,
                         uint32_t x2, uint32_t y2)
{
    enum { STEPS = 12 };

    move_to(display, x1, y1);
    sleep_ms(60);
    button(display, BTN_LEFT, WL_POINTER_BUTTON_STATE_PRESSED);
    sleep_ms(60);

    for (int step = 1; step <= STEPS; step++) {
        uint32_t x = x1 + (x2 - x1) * (uint32_t)step / STEPS;
        uint32_t y = y1 + (y2 - y1) * (uint32_t)step / STEPS;

        move_to(display, x, y);
        sleep_ms(20);
    }

    sleep_ms(60);
    button(display, BTN_LEFT, WL_POINTER_BUTTON_STATE_RELEASED);
    sleep_ms(120);
}

static void scroll_at(struct wl_display *display, uint32_t x, uint32_t y,
                     int steps)
{
    move_to(display, x, y);
    sleep_ms(50);
    zwlr_virtual_pointer_v1_axis_discrete(pointer, now_ms(),
                                           WL_POINTER_AXIS_VERTICAL_SCROLL,
                                           (double)steps * 15.0, steps);
    frame();
    wl_display_roundtrip(display);
    sleep_ms(150);
}

static uint32_t parse_u32(const char *text, const char *what)
{
    char *end = NULL;
    unsigned long value = strtoul(text, &end, 10);

    if (*text == '\0' || *end != '\0' || value > UINT32_MAX) {
        fprintf(stderr, "wlr-pointer: invalid %s: %s\n", what, text);
        exit(2);
    }
    return (uint32_t)value;
}

static void usage(FILE *stream)
{
    fprintf(stream,
            "usage: wlr-pointer [--width W] [--height H] <command>...\n"
            "\n"
            "commands:\n"
            "  move X Y\n"
            "  click X Y\n"
            "  drag X1 Y1 X2 Y2\n"
            "  scroll X Y STEPS\n"
            "  down [BUTTON]\n"
            "  up [BUTTON]\n");
}

int main(int argc, char **argv)
{
    if (argc < 2) {
        usage(stderr);
        return 2;
    }

    /* Width and height must come before commands. */
    int arg = 1;

    while (arg < argc && argv[arg][0] == '-' && argv[arg][1] == '-') {
        if (strcmp(argv[arg], "--width") == 0 && arg + 1 < argc) {
            width = parse_u32(argv[arg + 1], "width");
            arg += 2;
        } else if (strcmp(argv[arg], "--height") == 0 && arg + 1 < argc) {
            height = parse_u32(argv[arg + 1], "height");
            arg += 2;
        } else if (strcmp(argv[arg], "--help") == 0) {
            usage(stdout);
            return 0;
        } else {
            fprintf(stderr, "wlr-pointer: unknown option: %s\n", argv[arg]);
            usage(stderr);
            return 2;
        }
    }

    struct wl_display *display = wl_display_connect(NULL);

    if (display == NULL) {
        fprintf(stderr, "wlr-pointer: cannot connect to Wayland display\n");
        return 1;
    }

    struct wl_registry *registry = wl_display_get_registry(display);

    wl_registry_add_listener(registry, &registry_listener, NULL);
    wl_display_roundtrip(display);

    if (manager == NULL) {
        fprintf(stderr,
                "wlr-pointer: compositor does not support "
                "zwlr_virtual_pointer_v1\n");
        return 3;
    }

    pointer = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(manager,
                                                                     NULL);
    wl_display_roundtrip(display);

    while (arg < argc) {
        const char *command = argv[arg++];

        if (strcmp(command, "move") == 0 && arg + 1 < argc) {
            uint32_t x = parse_u32(argv[arg++], "x");
            uint32_t y = parse_u32(argv[arg++], "y");

            move_to(display, x, y);
        } else if (strcmp(command, "click") == 0 && arg + 1 < argc) {
            uint32_t x = parse_u32(argv[arg++], "x");
            uint32_t y = parse_u32(argv[arg++], "y");

            click_at(display, x, y);
        } else if (strcmp(command, "drag") == 0 && arg + 3 < argc) {
            uint32_t x1 = parse_u32(argv[arg++], "x1");
            uint32_t y1 = parse_u32(argv[arg++], "y1");
            uint32_t x2 = parse_u32(argv[arg++], "x2");
            uint32_t y2 = parse_u32(argv[arg++], "y2");

            drag_between(display, x1, y1, x2, y2);
        } else if (strcmp(command, "scroll") == 0 && arg + 2 < argc) {
            uint32_t x = parse_u32(argv[arg++], "x");
            uint32_t y = parse_u32(argv[arg++], "y");
            int steps = (int)strtol(argv[arg++], NULL, 10);

            scroll_at(display, x, y, steps);
        } else if (strcmp(command, "down") == 0) {
            uint32_t code = arg < argc ? parse_u32(argv[arg++], "button")
                                       : BTN_LEFT;

            button(display, code, WL_POINTER_BUTTON_STATE_PRESSED);
        } else if (strcmp(command, "up") == 0) {
            uint32_t code = arg < argc ? parse_u32(argv[arg++], "button")
                                       : BTN_LEFT;

            button(display, code, WL_POINTER_BUTTON_STATE_RELEASED);
        } else {
            fprintf(stderr, "wlr-pointer: invalid command: %s\n", command);
            usage(stderr);
            return 2;
        }
    }

    zwlr_virtual_pointer_v1_destroy(pointer);
    zwlr_virtual_pointer_manager_v1_destroy(manager);
    wl_registry_destroy(registry);
    wl_display_disconnect(display);
    return 0;
}
