#ifndef STCP_PSA_GUARD_H
#define STCP_PSA_GUARD_H

#include <stdbool.h>

/*
 * Thread-context only.
 *
 * A successful enter must be paired with leave.
 * Failed enter does not retain the mutex.
 *
 * mark_fault must be called by the transaction owner
 * before releasing the guard.
 *
 * No automatic recovery or fault reset.
 */
int stcp_psa_enter(void);
void stcp_psa_leave(void);
void stcp_psa_mark_fault(void);
bool stcp_psa_is_faulted(void);

#endif
