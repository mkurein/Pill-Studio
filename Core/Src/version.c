#include "version.h"

/* FW_VERSION is passed by the Makefile (git describe); STM32CubeIDE builds use "cube". */
#ifndef FW_VERSION
#define FW_VERSION "cube"
#endif

/* PING answers "<version> <date> <time>"; the superloop build adds " superloop"
 * so Pill Studio and hil.py can tell the two builds apart without SWD. */
#if defined(PRIM_USE_RTOS) && PRIM_USE_RTOS == 0
#define FW_VARIANT_TAG " superloop"
#else
#define FW_VARIANT_TAG ""
#endif

const char fw_version[] = FW_VERSION " " __DATE__ " " __TIME__ FW_VARIANT_TAG;
