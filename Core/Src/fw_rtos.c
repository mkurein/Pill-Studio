/*
 * FreeRTOS build (PRIM_USE_RTOS=1, the default): three tasks run app.c.
 *
 *   defaultTask  prio Normal       once a second: heartbeat, watchdog, Tick/DIAG log
 *   LedTask      prio Normal       every LED_TOGGLE_MS (tunables.h): toggle PC13
 *   Uart1Task    prio AboveNormal  frames from USART1 (queue, 20 ms gap = end)
 *
 * defaultTask is created by the CubeMX code in main.c (heap); LedTask and
 * Uart1Task use static stacks so their RAM shows up in the .map file.
 * Lean for 20 KB RAM: no timer task, no newlib re-entrancy per task, small
 * heap (FreeRTOSConfig.h). See docs/FREERTOS.md.
 */
#include "osal.h"

#if PRIM_USE_RTOS
#include "cmsis_os.h"
#include "app.h"
#include "uart.h"
#include "diag.h"
#include "DataFile.h"
#include "tunables.h"
#include <string.h>

extern osThreadId_t defaultTaskHandle;     /* main.c (CubeMX) */
TaskHandle_t LedTaskHandle, Uart1TaskHandle;

#define LED_STACK_WORDS   96u              /* measured ~124 bytes used */
#define UART_STACK_WORDS 256u              /* measured ~650 bytes used */
static StaticTask_t led_tcb, uart_tcb;
static StackType_t led_stack[LED_STACK_WORDS], uart_stack[UART_STACK_WORDS];

static volatile uint8_t uart_stalled;      /* fault injection 1 */

static void LedTask(void *arg)
{
    (void)arg;
    for (;;) {
        diag_wdg_alive(DIAG_WDG_LED);
        app_led_tick();
        vTaskDelay(pdMS_TO_TICKS(LED_TOGGLE_MS));
    }
}

static void Uart1Task(void *arg)
{
    (void)arg;
    uint8_t ch;
    log_printf("Uart1Task started\r\n");
    for (;;) {
        /* Idle: block until a byte arrives. Inside a frame: wait at most
         * UART_TIMEOUT_MS for the next byte; a longer gap ends the frame. */
        uint32_t wait = 500u;
        if (app_rx_busy()) {
            /* A blocking reply can overlap the next request. Count the
             * silence since RX interrupt, not since draining the queue. */
            uint32_t idle = uart1_rx_idle_ms();
            wait = idle < UART_TIMEOUT_MS ? UART_TIMEOUT_MS - idle : 0u;
        }
        diag_wdg_alive(DIAG_WDG_UART);     /* at least twice a second, also with a quiet line */
        if (uart1_rx_get(&ch, wait)) {
            uint32_t waiting = uart1_rx_waiting() + 1u;
            if (waiting > g_diag.queue_peak) g_diag.queue_peak = waiting;
            app_rx_byte(ch);
            continue;
        }
        if (app_rx_busy() && uart1_rx_idle_ms() >= UART_TIMEOUT_MS) app_rx_end();
    }
}

/* Called from main.c, USER CODE RTOS_QUEUES: before any task exists. */
void fw_rtos_init(void)
{
    uart1_rx_init();
    log_init();
    uart1_start_rx();   /* RX interrupt only after the queue exists */
    diag_pvd_start();
    diag_wdg_start();   /* from here the tasks must keep checking in */
}

/* Called from main.c, USER CODE RTOS_THREADS. */
void fw_rtos_threads(void)
{
    LedTaskHandle = xTaskCreateStatic(LedTask, "LedTask", LED_STACK_WORDS, NULL,
                                      tskIDLE_PRIORITY + osPriorityNormal, led_stack, &led_tcb);
    Uart1TaskHandle = xTaskCreateStatic(Uart1Task, "Uart1Task", UART_STACK_WORDS, NULL,
                                        tskIDLE_PRIORITY + osPriorityAboveNormal, uart_stack, &uart_tcb);
}

/* Body of defaultTask (StartDefaultTask in main.c). */
void fw_default_task(void)
{
    log_printf("Default Task running...\r\n");
    for (;;) {
        vTaskDelay(pdMS_TO_TICKS(1000));
        app_sys_tick();
    }
}

void fw_start(void)
{
    /* main.c starts the scheduler itself (CubeMX code) */
    osKernelStart();
    for (;;) {}
}

uint32_t fw_heap_free(void) { return (uint32_t)xPortGetFreeHeapSize(); }
uint32_t fw_heap_min(void)  { return (uint32_t)xPortGetMinimumEverFreeHeapSize(); }

static uint16_t stack_free_bytes(TaskHandle_t h)
{
    return h ? (uint16_t)(uxTaskGetStackHighWaterMark(h) * sizeof(StackType_t)) : 0;
}

void fw_stack_free(uint16_t out[3])
{
    out[0] = stack_free_bytes((TaskHandle_t)defaultTaskHandle);
    out[1] = stack_free_bytes(LedTaskHandle);
    out[2] = stack_free_bytes(Uart1TaskHandle);
}

uint16_t fw_tasks(uint8_t *payload, uint16_t room)
{
    /* run_time_us u32, count u8, then per task: name[8], state, priority,
     * stack_free u16 (bytes), run_time_us u32. At most 5 tasks fit a frame. */
    static TaskStatus_t ts[6];
    uint32_t total = 0;
    UBaseType_t n = uxTaskGetSystemState(ts, 6, &total);
    UBaseType_t fit = (UBaseType_t)((room - 5u) / 16u);
    if (n > fit) n = fit;
    memcpy(payload, &total, 4);
    payload[4] = (uint8_t)n;
    uint16_t plen = 5;
    for (UBaseType_t i = 0; i < n; i++) {
        uint8_t *r = payload + plen;
        size_t nl = strlen(ts[i].pcTaskName);
        uint16_t free_b = (uint16_t)(ts[i].usStackHighWaterMark * sizeof(StackType_t));
        memset(r, 0, 16);
        memcpy(r, ts[i].pcTaskName, nl > 8 ? 8 : nl);
        r[8] = (uint8_t)ts[i].eCurrentState;
        r[9] = (uint8_t)ts[i].uxCurrentPriority;
        memcpy(r + 10, &free_b, 2);
        memcpy(r + 12, &ts[i].ulRunTimeCounter, 4);
        plen += 16;
    }
    return plen;
}

void fw_stall_uart(void)
{
    uart_stalled = 1;
    vTaskSuspend(NULL);   /* called from Uart1Task: it stops checking in */
}

void vApplicationStackOverflowHook(TaskHandle_t xTask, char *pcTaskName)
{
    (void)xTask;
    diag_fault(DIAG_ERR_STACK_OVF, NULL, pcTaskName);
}

void vApplicationMallocFailedHook(void)
{
    diag_fault(DIAG_ERR_MALLOC, NULL, NULL);
}

#endif /* PRIM_USE_RTOS */
