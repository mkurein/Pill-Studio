/*
 * Superloop build (make VARIANT=superloop, PRIM_USE_RTOS=0): no FreeRTOS.
 * One loop in main() runs three jobs that never block:
 *
 *   job 0  UART  every pass   drain the RX ring, a 20 ms gap ends the frame
 *   job 1  LED   every LED_TOGGLE_MS (tunables.h)   toggle PC13
 *   job 2  SYS   every 1 s    heartbeat, watchdog, Tick/DIAG/LOOP log
 *
 * Time of every pass and of every job is measured with the same microsecond
 * counter that FreeRTOS uses for task statistics (diag_runtime_us) and lands
 * in g_diag (loop_*, job_max_us) and in the TASKS reply, so Pill Studio can
 * show the loop the way it shows tasks. See docs/SUPERLOOP.md.
 */
#include "osal.h"

#if !PRIM_USE_RTOS
#include "cmsis_os.h"
#include "app.h"
#include "uart.h"
#include "diag.h"
#include "DataFile.h"
#include "tunables.h"
#include <string.h>

#define JOB_UART 0u
#define JOB_LED  1u
#define JOB_SYS  2u

static const char *const job_name[3] = { "uart", "led", "sys" };
static uint32_t job_run_us[3];            /* CPU time per job, wraps like FreeRTOS counters */
static volatile uint8_t uart_stalled;     /* fault injection 1 */

/* Returns 1 if it had work: an empty poll counts as idle time of the loop. */
static int job_uart(void)
{
    uint8_t ch;
    int busy = 0;
    if (uart_stalled) return 0;           /* a stuck job: stops checking in */
    diag_wdg_alive(DIAG_WDG_UART);
    while (uart1_rx_get(&ch, 0)) {
        busy = 1;
        uint32_t waiting = uart1_rx_waiting() + 1u;
        if (waiting > g_diag.queue_peak) g_diag.queue_peak = waiting;
        app_rx_byte(ch);
    }
    /* The ISR stamps every byte, so a pass delayed by a long log line does
     * not shorten or stretch the gap. */
    if (app_rx_busy() && uart1_rx_idle_ms() >= UART_TIMEOUT_MS) { app_rx_end(); busy = 1; }
    return busy;
}

static int job_led(void)
{
    diag_wdg_alive(DIAG_WDG_LED);
    app_led_tick();
    return 1;
}

static int job_sys(void)
{
    app_sys_tick();
    return 1;
}

static void run_job(uint32_t id, int (*fn)(void))
{
    uint32_t t0 = diag_runtime_us();
    int busy = fn();
    uint32_t dt = diag_runtime_us() - t0;
    if (busy) job_run_us[id] += dt;       /* CPU share: only passes with work */
    if (dt > g_diag.job_max_us[id]) g_diag.job_max_us[id] = dt;
}

void fw_start(void)
{
    uart1_rx_init();
    log_init();
    uart1_start_rx();
    diag_pvd_start();
    diag_wdg_start();     /* from here every job must keep checking in */
    log_printf("Superloop running...\r\n");

    uint32_t next_led = HAL_GetTick() + LED_TOGGLE_MS;
    uint32_t next_sys = HAL_GetTick() + 1000u;
    for (;;) {
        uint32_t t0 = diag_runtime_us();
        uint32_t now = HAL_GetTick();

        run_job(JOB_UART, job_uart);
        /* (int32_t) difference: correct across the 49-day tick wrap */
        if ((int32_t)(now - next_led) >= 0) { next_led += LED_TOGGLE_MS; run_job(JOB_LED, job_led); }
        if ((int32_t)(now - next_sys) >= 0) { next_sys += 1000u; run_job(JOB_SYS, job_sys); }

        uint32_t dt = diag_runtime_us() - t0;
        g_diag.loop_count++;
        g_diag.loop_last_us = dt;
        if (dt > g_diag.loop_max_us) g_diag.loop_max_us = dt;
    }
}

uint32_t fw_heap_free(void) { return 0; }
uint32_t fw_heap_min(void)  { return 0; }

/* One stack (MSP) for the loop and all interrupts. */
void fw_stack_free(uint16_t out[3])
{
    out[0] = (uint16_t)diag_msp_free();
    out[1] = 0;
    out[2] = 0;
}

/* Same format as the FreeRTOS TASKS reply: a record per job and "loop" for
 * the rest of the time (polling between jobs = the idle time of the loop).
 * state 0 = the job ran in the last pass, 1 = waiting for its time. */
uint16_t fw_tasks(uint8_t *payload, uint16_t room)
{
    uint32_t total = diag_runtime_us();
    uint32_t busy = job_run_us[0] + job_run_us[1] + job_run_us[2];
    uint8_t n = 4;
    if (room < 5u + 16u * n) n = (uint8_t)((room - 5u) / 16u);
    memcpy(payload, &total, 4);
    payload[4] = n;
    uint16_t plen = 5;
    for (uint8_t i = 0; i < n; i++) {
        uint8_t *r = payload + plen;
        const char *name = i < 3 ? job_name[i] : "loop";
        uint32_t run = i < 3 ? job_run_us[i] : total - busy;
        uint16_t free_b = i == 3 ? (uint16_t)diag_msp_free() : 0;
        memset(r, 0, 16);
        memcpy(r, name, strlen(name));
        r[8] = (i == JOB_UART || i == 3) ? 0 : 1;
        r[9] = 0;
        memcpy(r + 10, &free_b, 2);
        memcpy(r + 12, &run, 4);
        plen += 16;
    }
    return plen;
}

void fw_stall_uart(void)
{
    uart_stalled = 1;     /* the loop goes on; the watchdog names UART (4) */
}

/* main.c is CubeMX code and still calls the CMSIS-RTOS API after USER CODE 2,
 * where the superloop never returns. These stubs only satisfy the linker. */
osStatus_t osKernelInitialize(void) { return osError; }
osStatus_t osKernelStart(void) { return osError; }
osThreadId_t osThreadNew(osThreadFunc_t func, void *argument, const osThreadAttr_t *attr)
{
    (void)func; (void)argument; (void)attr;
    return NULL;
}

#endif /* !PRIM_USE_RTOS */
