#ifndef APP_H
#define APP_H

/*
 * primGPT application: protocol on USART1, FRAM, LED, the once-a-second
 * system work. Shared by the FreeRTOS build (fw_rtos.c runs these from
 * tasks) and the superloop build (fw_superloop.c runs them as jobs).
 */

#include <stdint.h>
#include "fram.h"

extern fram_t fram;

void app_init(void);              /* FRAM setup and probe, logs the result          */

/* Frame assembly: bytes go in, a gap of UART_TIMEOUT_MS ends the frame. */
void app_rx_byte(uint8_t ch);
int  app_rx_busy(void);           /* 1 while a frame is being received              */
void app_rx_end(void);            /* checks CRC, runs the command, sends the reply  */

void app_led_tick(void);          /* once a second: blink PC13 unless set manually  */
void app_sys_tick(void);          /* once a second: heartbeat, watchdog, Tick, DIAG */

#endif /* APP_H */
