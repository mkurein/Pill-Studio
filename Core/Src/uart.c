#include "uart.h"
#include "DataFile.h"
#include "diag.h"
#include "osal.h"
#if PRIM_USE_RTOS
#include "queue.h"
#include "semphr.h"

/* Static: no heap is spent on them, their RAM is visible in the .map. */
QueueHandle_t uartQueue;                 /* USART1 RX bytes -> Uart1Task */
static StaticQueue_t uart_queue_cb;
static uint8_t uart_queue_buf[UART_BUF_SIZE];
static SemaphoreHandle_t log_mutex;      /* serialises USART3 output between tasks */
static StaticSemaphore_t log_mutex_cb;
#else
/* Superloop: the RX interrupt fills a ring buffer, the loop drains it.
 * One writer (ISR) and one reader (loop): no lock is needed for head/tail. */
#define RX_RING_SIZE 128u                /* power of two; 33 ms of bytes at 38400 */
static uint8_t rx_ring[RX_RING_SIZE];
static volatile uint32_t rx_head, rx_tail;
#endif

static volatile uint8_t uart1_rx_byte;   /* HAL receives one byte here per interrupt */
static volatile uint32_t rx_last_ms;     /* HAL tick of the last received byte */

/*********************************************************************
 * USART3 log (115200) — human/AI readable text
 *********************************************************************/
void log_init(void)
{
#if PRIM_USE_RTOS
    if (log_mutex == NULL) {
        log_mutex = xSemaphoreCreateMutexStatic(&log_mutex_cb);
    }
#endif
}

static void log_write(const char *buf, size_t len)
{
#if PRIM_USE_RTOS
    bool locked = false;
    if (log_mutex != NULL &&
        xTaskGetSchedulerState() == taskSCHEDULER_RUNNING &&
        (SCB->ICSR & SCB_ICSR_VECTACTIVE_Msk) == 0) {
        locked = (xSemaphoreTake(log_mutex, pdMS_TO_TICKS(200)) == pdTRUE);
    }
    HAL_UART_Transmit(&huart3, (uint8_t *)buf, (uint16_t)len, 100);
    if (locked) {
        xSemaphoreGive(log_mutex);
    }
#else
    /* one thread of execution: nobody can interleave a line */
    HAL_UART_Transmit(&huart3, (uint8_t *)buf, (uint16_t)len, 100);
#endif
}

void log_printf(const char *format, ...)
{
    char buffer[128];
    va_list args;
    va_start(args, format);
    int length = vsnprintf(buffer, sizeof(buffer), format, args);
    va_end(args);

    if (length <= 0) return;
    size_t tx_len = (size_t)length;
    if (tx_len >= sizeof(buffer)) tx_len = sizeof(buffer) - 1;
    log_write(buffer, tx_len);
}

/* printf() goes to the USART3 log as well (USART1 is a binary protocol port,
 * text there would corrupt protocol frames). */
int _write(int file, char *ptr, int len)
{
    (void)file;
    if (len > 0) log_write(ptr, (size_t)len);
    return len;
}

/*********************************************************************
 * USART1 (38400) — binary protocol port
 *********************************************************************/
void uart1_put_ch(char ch)
{
    HAL_UART_Transmit(&huart1, (uint8_t *)&ch, 1, 100);
}

void uart1_write(const uint8_t *data, uint16_t len)
{
    HAL_UART_Transmit(&huart1, (uint8_t *)data, len, 100 + len);
}

void uart1_put_u16(uint16_t data)
{
    uint8_t buffer[2] = { (uint8_t)(data >> 8), (uint8_t)data };
    uart1_write(buffer, 2);
}

void uart1_put_u32(uint32_t data)
{
    uint8_t buffer[4] = { (uint8_t)(data >> 24), (uint8_t)(data >> 16),
                          (uint8_t)(data >> 8), (uint8_t)data };
    uart1_write(buffer, 4);
}

/* Creates the RX queue (FreeRTOS) or empties the ring (superloop). */
void uart1_rx_init(void)
{
#if PRIM_USE_RTOS
    if (uartQueue == NULL) {
        uartQueue = xQueueCreateStatic(UART_BUF_SIZE, sizeof(uint8_t), uart_queue_buf, &uart_queue_cb);
    }
#else
    rx_head = rx_tail = 0;
#endif
}

/* Call once after uart1_rx_init(): arms the 1-byte RX interrupt. */
void uart1_start_rx(void)
{
    HAL_UART_Receive_IT(&huart1, (uint8_t *)&uart1_rx_byte, 1);
}

/* Next received byte. FreeRTOS: blocks the task up to wait_ms.
 * Superloop: never blocks, wait_ms is ignored. Returns 1 if *ch is valid. */
int uart1_rx_get(uint8_t *ch, uint32_t wait_ms)
{
#if PRIM_USE_RTOS
    return xQueueReceive(uartQueue, ch, pdMS_TO_TICKS(wait_ms)) == pdPASS;
#else
    (void)wait_ms;
    uint32_t t = rx_tail;
    if (t == rx_head) return 0;
    *ch = rx_ring[t & (RX_RING_SIZE - 1u)];
    rx_tail = t + 1u;
    return 1;
#endif
}

/* Bytes received but not read yet. */
uint32_t uart1_rx_waiting(void)
{
#if PRIM_USE_RTOS
    return (uint32_t)uxQueueMessagesWaiting(uartQueue);
#else
    return rx_head - rx_tail;
#endif
}

/* Milliseconds since the last byte arrived (the frame-end gap). */
uint32_t uart1_rx_idle_ms(void)
{
    return HAL_GetTick() - rx_last_ms;
}

/*********************************************************************
 * RX interrupt: push every byte into the FreeRTOS queue or the ring buffer.
 * Frame boundaries are detected by an inter-byte gap (app.c).
 *********************************************************************/
void HAL_UART_RxCpltCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance != USART1) return;

    uint8_t ch = uart1_rx_byte;
    rx_last_ms = HAL_GetTick();
#if PRIM_USE_RTOS
    BaseType_t xHigherPriorityTaskWoken = pdFALSE;

    if (uartQueue == NULL ||
        xQueueSendFromISR(uartQueue, &ch, &xHigherPriorityTaskWoken) != pdPASS) {
        g_diag.queue_full++;
    }

    HAL_UART_Receive_IT(&huart1, (uint8_t *)&uart1_rx_byte, 1);
    portYIELD_FROM_ISR(xHigherPriorityTaskWoken);
#else
    uint32_t h = rx_head;
    if (h - rx_tail >= RX_RING_SIZE) {
        g_diag.queue_full++;             /* the loop did not drain in time */
    } else {
        rx_ring[h & (RX_RING_SIZE - 1u)] = ch;
        rx_head = h + 1u;
    }
    HAL_UART_Receive_IT(&huart1, (uint8_t *)&uart1_rx_byte, 1);
#endif
}

/* Overrun / framing / noise error: HAL aborts reception, so it must be
 * re-armed here, otherwise USART1 goes deaf until reset. */
void HAL_UART_ErrorCallback(UART_HandleTypeDef *huart)
{
    if (huart->Instance != USART1) return;

    g_diag.uart_err++;
    __HAL_UART_CLEAR_PEFLAG(huart);   /* SR then DR read clears PE/FE/NE/ORE */
    HAL_UART_Receive_IT(&huart1, (uint8_t *)&uart1_rx_byte, 1);
}
