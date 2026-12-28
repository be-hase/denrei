/*
 * denrei-device: pairing with Macs, finding them, and the channel to each
 * (daemon/crates/denrei-device; docs/spec/04-transport.md).
 *
 * A device is behind an id that is never used again within the process. Calls may come from any
 * thread. A command is JSON, and so is its answer: the type Command of the crate says what. What
 * is handed over, either way, is read during the call and not kept.
 *
 * What the device needs of the app, it asks through the functions of denrei_device_platform, from
 * threads of its own, and from the caller's during denrei_device_call. They must not wait for a
 * thread that may be in a call here.
 *
 * The Rust crate checks that this header matches its ABI (daemon/crates/denrei-ios).
 */

#ifndef DENREI_DEVICE_H
#define DENREI_DEVICE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "denrei_app.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Results. */
#define DENREI_DEVICE_OK 0
/* There is no such device, or it was closed. */
#define DENREI_DEVICE_CLOSED -1
/* It isn't a command the crate can read (nothing was done), or a pointer is null. */
#define DENREI_DEVICE_INVALID -2
/* The call panicked. The device can still be used. */
#define DENREI_DEVICE_PANICKED -3

/* Where post puts its answer. */
typedef struct denrei_device_reply denrei_device_reply;

/* The app around the device. Every function gets context. */
typedef struct denrei_device_platform {
    void *context;
    /* Something happened: kind, about the Mac host (none: length 0), as JSON. In order for one
     * Mac. link is the number of the link that says it, 0 for what none says. */
    void (*event)(void *context, uint64_t link, const uint8_t *host, size_t host_len, const uint8_t *kind, size_t kind_len, const uint8_t *json, size_t json_len);
    /* Stores a Mac whose details changed (JSON). False if it couldn't be. It must not call the
     * device, which waits for it with its Macs locked. */
    bool (*store)(void *context, const uint8_t *record, size_t len);
    /* Signs a message with the device's key (ECDSA P-256 over SHA-256), as r and s of 32 bytes
     * each. False if it can't. */
    bool (*sign)(void *context, const uint8_t *message, size_t len, uint8_t *signature);
    /* POSTs JSON over HTTPS, within 20 s and without following redirects, and calls
     * denrei_device_answer before it returns: {"status", "retry_after", "body"} or {"error"}. */
    void (*post)(void *context, const uint8_t *url, size_t url_len, const uint8_t *body, size_t body_len, denrei_device_reply *reply);
    /* A line for the log. */
    void (*log)(void *context, const uint8_t *line, size_t len);
    /* The device needs context no more: called once, last of all, possibly some time after
     * denrei_device_close. */
    void (*release)(void *context);
} denrei_device_platform;

/* A device as setup (JSON) describes it: the app's version and build, the gateway, the keys and
 * the paired Macs. 0 if there can't be one: log says why, and release is called all the same,
 * unless platform is null or misses a function. */
uint64_t denrei_device_open(const denrei_device_platform *platform, const uint8_t *setup, size_t len);

/* Runs a command. The answer is as those of denrei_app.h, given back with denrei_app_free. */
int32_t denrei_device_call(uint64_t device, const uint8_t *command, size_t len, denrei_app_answer *answer);

/* The answer of a post, given during it, also from another thread. The last one counts. */
void denrei_device_answer(denrei_device_reply *reply, const uint8_t *answer, size_t len);

/* The device goes, with its connections. It waits for nothing: an event may still come. */
void denrei_device_close(uint64_t device);

#ifdef __cplusplus
}
#endif

#endif
