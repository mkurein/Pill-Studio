#ifndef OSAL_H
#define OSAL_H

/*
 * Thin layer between the application (app.c, uart.c, fram.c) and the way the
 * firmware runs: FreeRTOS tasks or a bare-metal superloop.
 *
 *   make                     -> PRIM_USE_RTOS=1, FreeRTOS (default, also CubeIDE)
 *   make VARIANT=superloop   -> PRIM_USE_RTOS=0, no FreeRTOS at all
 *
 * The protocol, the diagnostics (g_diag), the log and the watchdog are the
 * same in both; only scheduling differs. See docs/SUPERLOOP.md.
 */

#include <stdint.h>
#include "main.h"            /* HAL of this board (F1 or F4) */

#ifndef PRIM_USE_RTOS
#define PRIM_USE_RTOS 1
#endif

#define FW_KIND_RTOS       0u
#define FW_KIND_SUPERLOOP  1u

#if PRIM_USE_RTOS
#define FW_KIND FW_KIND_RTOS
#include "FreeRTOS.h"
#include "task.h"

static inline int os_running(void)
{
    return xTaskGetSchedulerState() == taskSCHEDULER_RUNNING;
}

/* Blocks the calling task; before the scheduler starts it spins on HAL tick. */
static inline void os_delay_ms(uint32_t ms)
{
    if (os_running()) vTaskDelay(pdMS_TO_TICKS(ms));
    else HAL_Delay(ms);
}

/* Lets other tasks run while a driver waits for hardware. */
static inline void os_yield_wait(void)
{
    if (os_running()) vTaskDelay(1);
}
#else
#define FW_KIND FW_KIND_SUPERLOOP

static inline int os_running(void) { return 0; }
static inline void os_delay_ms(uint32_t ms) { HAL_Delay(ms); }
/* A superloop has nobody to yield to: the caller just keeps polling. */
static inline void os_yield_wait(void) {}
#endif

/* ---- provided by the variant (fw_rtos.c or fw_superloop.c) ---------------- */

/* Starts the scheduler or the loop. Never returns. */
void fw_start(void);

/* Heap of the RTOS (0 in the superloop: it has none). */
uint32_t fw_heap_free(void);
uint32_t fw_heap_min(void);

/* Free stack bytes of the three activities: default/sys, LED, UART. */
void fw_stack_free(uint16_t out[3]);

/* TASKS payload: run time u32, count u8, count x 16-byte records. Returns length. */
uint16_t fw_tasks(uint8_t *payload, uint16_t room);

/* Fault injection 1: the UART activity stops checking in with the watchdog. */
void fw_stall_uart(void);

#endif /* OSAL_H */
