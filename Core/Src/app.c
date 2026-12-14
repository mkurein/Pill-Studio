/*
 * primGPT application logic, the same in the FreeRTOS and the superloop build.
 * Who calls what and how often is decided by fw_rtos.c / fw_superloop.c.
 * Protocol: docs/PROTOCOL.md. Moved here from main.c in 0.6.0.
 */
#include "app.h"
#include "osal.h"
#include "DataFile.h"
#include "uart.h"
#include "crc16.h"
#include "diag.h"
#include "version.h"
#include <string.h>

fram_t fram;
static fram_cfg_t cfgFRAM;
/* Workbench F103C8T has no external SPI memory. */
static const int has_fram = 0;
static volatile uint8_t led_manual = 0;   /* 1: LED driven by CMD_LED, 0: blinks */

static uint8_t command[UART_BUF_SIZE];    /* frame being received */
static uint16_t cmd_len;
static uint8_t cmd_overflow;

void app_init(void)
{
    if (!has_fram) return;
    fram_cfg_setup(&cfgFRAM);
    fram_init(&fram, &cfgFRAM);
    uint8_t sr[2];
    int ok = fram_probe(&fram, sr);
    log_printf("FRAM probe=%s sr=%02X/%02X mem=%s jedec=%06lX\r\n", ok == 0 ? "OK" : "FAIL",
               sr[0], sr[1], fram_kind(&fram), fram.jedec);
}

/* Reply: ID_BU | status | payload | CRC16 (LSB first) */
static void send_reply(uint8_t status, const uint8_t *payload, uint16_t len)
{
    static uint8_t out[UART_BUF_SIZE];   /* static: keeps the UART stack small */
    if (len > sizeof(out) - 4) len = sizeof(out) - 4;
    out[0] = ID_BU;
    out[1] = status;
    if (len) memcpy(&out[2], payload, len);
    uint16_t crc = crc16(out, (uint16_t)(len + 2));
    out[len + 2] = (uint8_t)(crc & 0xFF);
    out[len + 3] = (uint8_t)(crc >> 8);
    uart1_write(out, (uint16_t)(len + 4));
}

typedef struct __attribute__((packed)) {
    uint32_t uptime_ms;
    uint32_t reset_cause;
    uint32_t boot_count;
    uint32_t heartbeat;
    uint32_t heap_free;            /* superloop: 0, it has no RTOS heap */
    uint32_t heap_min;
    uint16_t stack_free_default;   /* bytes; superloop: main stack (MSP) */
    uint16_t stack_free_led;
    uint16_t stack_free_uart;
    uint32_t rx_frames;
    uint32_t rx_crc_err;
    uint32_t uart_err;
    uint32_t queue_full;
    uint32_t fram_ok;
    uint32_t fram_fail;
    uint8_t  led_odr;
    uint8_t  led_manual;
} status_reply_t;

static void fill_status(status_reply_t *st)
{
    uint16_t stk[3];
    fw_stack_free(stk);
    st->uptime_ms   = HAL_GetTick();
    st->reset_cause = g_diag.reset_cause;
    st->boot_count  = g_diag.boot_count;
    st->heartbeat   = g_diag.heartbeat;
    st->heap_free   = fw_heap_free();
    st->heap_min    = fw_heap_min();
    st->stack_free_default = stk[0];
    st->stack_free_led     = stk[1];
    st->stack_free_uart    = stk[2];
    st->rx_frames  = g_diag.rx_frames;
    st->rx_crc_err = g_diag.rx_crc_err;
    st->uart_err   = g_diag.uart_err;
    st->queue_full = g_diag.queue_full;
    st->fram_ok    = g_diag.fram_ok;
    st->fram_fail  = g_diag.fram_fail;
    st->led_odr    = (GPIOC->ODR & GPIO_PIN_13) ? 1 : 0;
    st->led_manual = led_manual;
}

/* FRAM write/read-back of a pseudo-random pattern; original content is restored.
 * payload: [mismatches, first_bad_index, expected, got] */
#define FRAM_TEST_ADDR 0x7F00u
#define FRAM_TEST_LEN  64u
static uint8_t fram_pattern_test(uint8_t *payload)
{
    static uint8_t saved[FRAM_TEST_LEN], pat[FRAM_TEST_LEN], rd[FRAM_TEST_LEN];
    uint8_t seed = (uint8_t)HAL_GetTick();
    uint8_t bad = 0, first = 0xFF, exp = 0, got = 0;

    fram_read(&fram, FRAM_TEST_ADDR, saved, FRAM_TEST_LEN);
    for (uint32_t i = 0; i < FRAM_TEST_LEN; i++) pat[i] = (uint8_t)(i * 37u + seed);
    fram_write(&fram, FRAM_TEST_ADDR, pat, FRAM_TEST_LEN);
    fram_read(&fram, FRAM_TEST_ADDR, rd, FRAM_TEST_LEN);
    for (uint32_t i = 0; i < FRAM_TEST_LEN; i++) {
        if (rd[i] != pat[i]) {
            if (bad == 0) { first = (uint8_t)i; exp = pat[i]; got = rd[i]; }
            if (bad < 255) bad++;
        }
    }
    fram_write(&fram, FRAM_TEST_ADDR, saved, FRAM_TEST_LEN);

    payload[0] = bad; payload[1] = first; payload[2] = exp; payload[3] = got;
    return bad ? ST_FAIL : ST_OK;
}

static void handle_frame(const uint8_t *cmd, uint16_t len)
{
    static uint8_t payload[UART_BUF_SIZE - 4];
    uint16_t plen = 0;
    uint8_t status = ST_OK;
    uint16_t nargs = (uint16_t)(len - 3);     /* without CMD and CRC16 */

    g_diag.last_cmd = cmd[0];

    switch (cmd[0]) {
    case CMD_PING:
        plen = (uint16_t)strlen(fw_version);
        memcpy(payload, fw_version, plen);
        break;

    case CMD_LED:
        if (nargs < 1 || cmd[1] > 2) { status = ST_BAD_ARG; break; }
        if (cmd[1] == 2) {
            led_manual = 0;
        } else {
            led_manual = 1;
            /* Blue Pill LED on PC13 is active-low */
            HAL_GPIO_WritePin(GPIOC, GPIO_PIN_13, cmd[1] ? GPIO_PIN_RESET : GPIO_PIN_SET);
        }
        break;

    case CMD_LED_GET:
        payload[0] = (GPIOC->ODR & GPIO_PIN_13) ? 1 : 0;
        payload[1] = led_manual;
        plen = 2;
        break;

    case CMD_FRAM: {
        if (!has_fram) { status = ST_UNKNOWN_CMD; break; }
        uint8_t sub = nargs ? cmd[1] : 0;
        if (sub == 0) {
            static const char wr_data[7] = "KUREIN";
            char rd_data[7] = {0};
            fram_write(&fram, 0x0150, (uint8_t *)wr_data, sizeof(wr_data));
            fram_read(&fram, 0x0150, (uint8_t *)rd_data, sizeof(rd_data));
            status = memcmp(wr_data, rd_data, sizeof(wr_data)) ? ST_FAIL : ST_OK;
            memcpy(payload, rd_data, sizeof(rd_data));
            plen = sizeof(rd_data);
        } else if (sub == 1) {
            status = fram_probe(&fram, payload) == 0 ? ST_OK : ST_FAIL;
            plen = 2;
        } else if (sub == 2) {
            status = fram_pattern_test(payload);
            plen = 4;
        } else {
            status = ST_BAD_ARG;
            break;
        }
        if (status == ST_OK) g_diag.fram_ok++; else g_diag.fram_fail++;
        log_printf("TEST fram sub=%u result=%s\r\n", sub, status == ST_OK ? "OK" : "FAIL");
        break;
    }

    case CMD_STATUS: {
        status_reply_t st;
        fill_status(&st);
        memcpy(payload, &st, sizeof(st));
        plen = sizeof(st);
        break;
    }

    case CMD_STATS: {
        /* superloop: "task switches" are loop passes, SysTick is not used (0) */
        uint16_t msp[2] = { (uint16_t)diag_msp_free(), (uint16_t)g_diag.msp_size };
        uint32_t c[5] = { FW_KIND == FW_KIND_SUPERLOOP ? g_diag.loop_count : g_diag.ctx_switches,
                          g_diag.irq_systick, g_diag.irq_tick, g_diag.irq_usart1, g_diag.pvd_count };
        memcpy(payload, msp, 4);
        memcpy(payload + 4, c, 20);
        plen = 24;
        break;
    }

    case CMD_TASKS:
        plen = fw_tasks(payload, sizeof(payload));
        break;

    case CMD_RESET:
        send_reply(ST_OK, NULL, 0);
        log_printf("RESET by command\r\n");
        os_delay_ms(20);
        NVIC_SystemReset();
        break;

    case CMD_FAULT: {
        /* Fault injection for tests: the reply goes out first. */
        uint8_t what = nargs ? cmd[1] : 0xFF;
        if (what > 4) { status = ST_BAD_ARG; break; }
        if (what == 0) { diag_fault_clear(); break; }
        if (what == 4) { EXTI->SWIER |= 1u << 16; break; }   /* as if VDD dipped */
        send_reply(ST_OK, NULL, 0);
        log_printf("TEST fault=%u\r\n", what);
        os_delay_ms(20);
        if (what == 1) fw_stall_uart();             /* stops checking in: watchdog resets */
        if (what == 2) diag_assert(__FILE__, __LINE__);
        if (what == 3) *(volatile uint32_t *)0xFFFFFFF0u = 0;
        return;
    }

    default:
        status = ST_UNKNOWN_CMD;
        break;
    }
    send_reply(status, payload, plen);
}

void app_rx_byte(uint8_t ch)
{
    if (cmd_len < UART_BUF_SIZE) command[cmd_len++] = ch;
    else cmd_overflow = 1;
}

int app_rx_busy(void)
{
    return cmd_len != 0;
}

void app_rx_end(void)
{
    if (cmd_len == 0) return;
    HAL_GPIO_TogglePin(GPIOC, GPIO_PIN_15);   /* frame activity (scope probe) */
    if (cmd_overflow) {
        g_diag.rx_overflow++;
        send_reply(ST_OVERFLOW, NULL, 0);
    } else if (cmd_len < 3 || !process_crc(command, cmd_len, true)) {
        g_diag.rx_crc_err++;
        send_reply(ST_BAD_CRC, NULL, 0);
    } else {
        g_diag.rx_frames++;
        handle_frame(command, cmd_len);
    }
    cmd_len = 0;
    cmd_overflow = 0;
}

void app_led_tick(void)
{
    if (!led_manual) HAL_GPIO_TogglePin(GPIOC, GPIO_PIN_13);
}

void app_sys_tick(void)
{
    static uint32_t diag_divider;
    g_diag.heartbeat++;
    diag_wdg_supervise();
    log_printf("Tick:%lu\r\n", HAL_GetTick());

    /* Lightweight runtime diagnostics every 5 seconds (one parsable line). */
    if (++diag_divider >= 5) {
        uint16_t stk[3];
        diag_divider = 0;
        fw_stack_free(stk);
        log_printf("DIAG heap_free=%lu heap_min=%lu heap_total=%lu stk_free D=%u L=%u U=%u rx=%lu crc_err=%lu uart_err=%lu\r\n",
                   fw_heap_free(), fw_heap_min(),
#if PRIM_USE_RTOS
                   (uint32_t)configTOTAL_HEAP_SIZE,
#else
                   0ul,
#endif
                   stk[0], stk[1], stk[2],
                   g_diag.rx_frames, g_diag.rx_crc_err, g_diag.uart_err);
        if (FW_KIND == FW_KIND_SUPERLOOP) {
            log_printf("LOOP n=%lu last_us=%lu max_us=%lu uart_us=%lu led_us=%lu sys_us=%lu\r\n",
                       g_diag.loop_count, g_diag.loop_last_us, g_diag.loop_max_us,
                       g_diag.job_max_us[0], g_diag.job_max_us[1], g_diag.job_max_us[2]);
        }
    }
}
