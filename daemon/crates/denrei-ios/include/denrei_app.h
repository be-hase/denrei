/*
 * denrei-app: what the app makes of the Mac's messages and of what the user does
 * (daemon/crates/denrei-app; docs/adr/0033-one-app-core-in-rust.md).
 *
 * A host is the sessions of one paired Mac, behind an id that is never used again within the
 * process. Calls may come from any thread; those about one host go one after the other. A call
 * takes JSON and gives JSON: the types Call and Question of the crate say what. What is handed over
 * is read during the call and not kept.
 *
 * Every call that gives an answer writes it to *answer, an empty one unless it returns
 * DENREI_APP_OK. The caller owns it, and gives it back with denrei_app_free, once.
 *
 * The Rust crate checks that this header matches its ABI (daemon/crates/denrei-ios).
 */

#ifndef DENREI_APP_H
#define DENREI_APP_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Results. */
#define DENREI_APP_OK 0
/* There is no such host, or it was closed. */
#define DENREI_APP_CLOSED -1
/* It isn't a call the crate can read (nothing changed), or a pointer is null. */
#define DENREI_APP_INVALID -2
/* The call panicked. The host can still be used. */
#define DENREI_APP_PANICKED -3

typedef struct denrei_app_answer {
    uint8_t *bytes;
    size_t len;
} denrei_app_answer;

/* A host with nothing in it yet; 0 if there can't be one. */
uint64_t denrei_app_open(void);

/* Something the Mac said or the user did, and what changed with it. */
int32_t denrei_app_tell(uint64_t host, const uint8_t *call, size_t len, denrei_app_answer *answer);

/* A question that is about no Mac. */
int32_t denrei_app_ask(const uint8_t *question, size_t len, denrei_app_answer *answer);

/* Takes an answer back. */
void denrei_app_free(denrei_app_answer answer);

/* The host goes, after the calls that use it. Calls with its id return DENREI_APP_CLOSED. */
void denrei_app_close(uint64_t host);

#ifdef __cplusplus
}
#endif

#endif
