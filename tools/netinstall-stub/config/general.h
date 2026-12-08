/* Horcrux netinstall boot stub: iPXE build options (copied to src/config/local/general.h by build-ipxe.sh) */
#define DOWNLOAD_PROTO_HTTP	/* the netinstall server speaks plain HTTP on the LAN for boot files */
#define IMAGE_SCRIPT		/* the embedded script and the server's boot.ipxe */
#define SHIM_CMD		/* `shim`: boot the signed kernel through shim under Secure Boot */
#define PING_CMD		/* diagnostics from the iPXE shell */
#define NSLOOKUP_CMD
#define POWEROFF_CMD
#define REBOOT_CMD
#define VLAN_CMD
#undef NET_PROTO_STP
#undef SANBOOT_PROTO_ISCSI	/* the stub never boots a SAN disk */
#undef SANBOOT_PROTO_AOE
#undef SANBOOT_PROTO_IB_SRP
#undef SANBOOT_PROTO_FCP
#undef SANBOOT_PROTO_HTTP
#undef DOWNLOAD_PROTO_NFS
