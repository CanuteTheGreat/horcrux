/* Horcrux netinstall boot stub: consoles. BIOS builds mirror the screen on COM1 (headless CI checks, serial consoles);
 * EFI builds use the firmware console only (the firmware already mirrors it where a UART exists). */
#if defined ( PLATFORM_pcbios )
  #define CONSOLE_SERIAL
#endif
