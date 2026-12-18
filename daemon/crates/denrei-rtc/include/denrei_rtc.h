/*
 * denrei-rtc: the internet path of denrei (docs/spec/04-transport.md#denrei-rtc).
 *
 * Instances and attempts are uint64_t ids, never pointers, and never reused within the
 * process. Every input buffer is copied before the call returns. Deadlines are relative
 * milliseconds, converted to the monotonic clock during the call. Calls are non-blocking and
 * may come from any thread, the callback included.
 *
 * Events arrive through the callback, on the instance's thread. An event's bytes are valid
 * only during the callback, which copies what it needs and returns at once. The context is
 * used until DENREI_RTC_EVENT_RELEASED, the instance's last event.
 *
 * The Rust crate checks that this header matches its ABI (src/ffi.rs).
 */

#ifndef DENREI_RTC_H
#define DENREI_RTC_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Results. */
#define DENREI_RTC_OK 0
/* The instance is closing or freed, or the attempt is closed or unknown. */
#define DENREI_RTC_CLOSED -1
/* The command queue is full; nothing changed. */
#define DENREI_RTC_BUSY -2
/* An argument breaks a limit: a malformed ice, a frame above 512 KiB, a null pointer. */
#define DENREI_RTC_INVALID -3
/* The call doesn't fit the attempt's state: a second apply_remote, send before open. */
#define DENREI_RTC_REFUSED -4
/* A panic stopped the instance; only denrei_rtc_free still acts. */
#define DENREI_RTC_POISONED -5

/* Roles. */
#define DENREI_RTC_ROLE_DEVICE 0
#define DENREI_RTC_ROLE_HOST 1

/* Event kinds. */
#define DENREI_RTC_EVENT_GATHERED 1 /* bytes: the ice JSON */
#define DENREI_RTC_EVENT_OPEN 2     /* bytes: the selected pair, as text */
#define DENREI_RTC_EVENT_FRAME 3    /* bytes: one frame payload */
#define DENREI_RTC_EVENT_WRITTEN 4  /* value: frames handed to SCTP whole so far */
#define DENREI_RTC_EVENT_CLOSED 5   /* reason; bytes: the detail, UTF-8 */
#define DENREI_RTC_EVENT_RELEASED 6 /* attempt 0; the last event of the instance */

/* Reasons of DENREI_RTC_EVENT_CLOSED. */
#define DENREI_RTC_REASON_NONE 0
#define DENREI_RTC_REASON_NOT_CONNECTED 1
#define DENREI_RTC_REASON_FINGERPRINT 2
#define DENREI_RTC_REASON_DISCONNECTED 3
#define DENREI_RTC_REASON_PEER_CLOSED 4
#define DENREI_RTC_REASON_PROTOCOL 5
#define DENREI_RTC_REASON_FLOODING 6
#define DENREI_RTC_REASON_SEND_QUEUE_FULL 7
#define DENREI_RTC_REASON_NO_CANDIDATES 8
#define DENREI_RTC_REASON_INTERNAL 9
#define DENREI_RTC_REASON_LOCAL 10

typedef struct denrei_rtc_event {
    uint64_t instance;
    uint64_t attempt;
    int32_t kind;
    int32_t reason;
    uint64_t value;
    const uint8_t *bytes;
    size_t len;
} denrei_rtc_event;

typedef void (*denrei_rtc_callback)(void *context, const denrei_rtc_event *event);

/* Starts an instance. config is JSON: {"stun": ["stun:host:port", ...], "interfaces":
 * ["en0", ...], "port_mapping": true}, all optional (an empty buffer is {}). Returns the instance id, or 0 if the
 * configuration is invalid, the callback is null or the thread can't start. */
uint64_t denrei_rtc_new(const uint8_t *config, size_t config_len, denrei_rtc_callback callback, void *context);

/* Starts an attempt as DENREI_RTC_ROLE_DEVICE or DENREI_RTC_ROLE_HOST. Its id is written to
 * out_attempt before any event for it. */
int32_t denrei_rtc_begin(uint64_t instance, int32_t role, uint32_t open_within_ms, uint64_t *out_attempt);

/* Applies the peer's ice JSON, once per attempt. open_within_ms can only make the
 * attempt's deadline earlier. */
int32_t denrei_rtc_apply_remote(uint64_t instance, uint64_t attempt, const uint8_t *ice, size_t ice_len, uint32_t open_within_ms);

/* Queues one frame payload, at most 512 KiB, on an open attempt. */
int32_t denrei_rtc_send(uint64_t instance, uint64_t attempt, const uint8_t *frame, size_t len);

/* The caller has taken the next n frames delivered on the attempt. */
int32_t denrei_rtc_consumed(uint64_t instance, uint64_t attempt, uint32_t n);

/* Closes the attempt (DENREI_RTC_REASON_LOCAL). Works when the command queue is full. */
int32_t denrei_rtc_close(uint64_t instance, uint64_t attempt);

/* Interface names in the platform's order (NWPathMonitor's), as a JSON array of strings,
 * for later attempts. */
int32_t denrei_rtc_set_interfaces(uint64_t instance, const uint8_t *names, size_t len);

/* Removes the instance and returns at once, also when called from the callback. Its
 * attempts close (DENREI_RTC_REASON_LOCAL), then DENREI_RTC_EVENT_RELEASED follows. */
int32_t denrei_rtc_free(uint64_t instance);

#ifdef __cplusplus
}
#endif

#endif /* DENREI_RTC_H */
