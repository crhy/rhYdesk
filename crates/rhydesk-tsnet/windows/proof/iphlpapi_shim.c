// Copyright (c) rhYdesk contributors
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The wine stand-in for iphlpapi.dll (task rk3m, issue #5). Wine's iphlpapi
// has no InitializeIpInterfaceEntry, which tsnet's network monitor pulls in
// through golang.zx2c4.com/wireguard/windows/tunnel/winipcfg, so the proof
// ships this DLL beside the program: the two MIB entry points tsnet needs and
// GetAdaptersAddresses built from the older GetAdaptersInfo wine does
// implement. Real Windows has all of them, so none of this ships - it exists
// only so the proof runs here.

// The adapter structs mingw guards behind a newer Windows target.
#define _WIN32_WINNT 0x0A00
#define NTDDI_VERSION 0x0A000000

#include <winsock2.h>
#include <iphlpapi.h>
#include <windows.h>

DWORD WINAPI InitializeIpInterfaceEntry(void *row, UINT family) {
    (void)row;
    (void)family;
    return ERROR_SUCCESS;
}

DWORD WINAPI UninitializeIpInterfaceEntry(void *row, UINT family) {
    (void)row;
    (void)family;
    return ERROR_SUCCESS;
}

// The change notifications tsnet's monitor registers: the proof is a short
// run, so no notifications are ever delivered - the handles are just tokens.
DWORD WINAPI NotifyIpInterfaceChange(ULONG family, void *callback, void *context,
                                     BOOLEAN initialNotification, void **handle) {
    (void)family;
    (void)callback;
    (void)context;
    (void)initialNotification;
    *handle = (void *)1;
    return ERROR_SUCCESS;
}

DWORD WINAPI NotifyRouteChange2(ULONG family, void *callback, void *context,
                                BOOLEAN initialNotification, void **handle) {
    (void)family;
    (void)callback;
    (void)context;
    (void)initialNotification;
    *handle = (void *)2;
    return ERROR_SUCCESS;
}

DWORD WINAPI NotifyUnicastIpAddressChange(ULONG family, void *callback, void *context,
                                          BOOLEAN initialNotification, void **handle) {
    (void)family;
    (void)callback;
    (void)context;
    (void)initialNotification;
    *handle = (void *)3;
    return ERROR_SUCCESS;
}

DWORD WINAPI CancelMibChangeNotify2(void *handle) {
    (void)handle;
    return ERROR_SUCCESS;
}

// The MIB tables tsnet's monitor reads: empty ones, so the monitor sees an
// adapter list and no routes or interface rows. Zero rows means nothing is
// parsed, only the table header.
typedef struct {
    WORD Size;
    WORD Reserved;
    ULONG NumberOfRows;
    BYTE Rows[1];
} SHIM_IP_FORWARD_TABLE;

typedef struct {
    WORD Size;
    WORD Reserved;
    ULONG NumberOfInterfaceRows;
    BYTE Rows[1];
} SHIM_IP_INTERFACE_TABLE;

typedef struct {
    WORD Size;
    WORD Reserved;
    ULONG NumberOfRows;
    BYTE Rows[1];
} SHIM_UNICAST_TABLE;

static SHIM_IP_FORWARD_TABLE *alloc_table(ULONG rows) {
    SHIM_IP_FORWARD_TABLE *t = HeapAlloc(GetProcessHeap(), 0, sizeof(*t) + rows * 64);
    if (t == NULL) {
        return NULL;
    }
    ZeroMemory(t, sizeof(*t) + rows * 64);
    t->Size = sizeof(*t);
    t->NumberOfRows = rows;
    return t;
}

DWORD WINAPI GetIpForwardTable2(ULONG family, void **table) {
    (void)family;
    SHIM_IP_FORWARD_TABLE *t = alloc_table(0);
    if (t == NULL) {
        return ERROR_OUTOFMEMORY;
    }
    *table = t;
    return ERROR_SUCCESS;
}

DWORD WINAPI GetIpForwardEntry2(void *row) {
    (void)row;
    return ERROR_NO_DATA;
}

DWORD WINAPI GetIpInterfaceTable(ULONG family, void **table) {
    (void)family;
    SHIM_IP_INTERFACE_TABLE *t = HeapAlloc(GetProcessHeap(), 0, sizeof(*t));
    if (t == NULL) {
        return ERROR_OUTOFMEMORY;
    }
    ZeroMemory(t, sizeof(*t));
    t->Size = sizeof(*t);
    t->NumberOfInterfaceRows = 0;
    *table = t;
    return ERROR_SUCCESS;
}

DWORD WINAPI GetUnicastIpAddressTable(ULONG family, void **table) {
    (void)family;
    SHIM_UNICAST_TABLE *t = HeapAlloc(GetProcessHeap(), 0, sizeof(*t));
    if (t == NULL) {
        return ERROR_OUTOFMEMORY;
    }
    ZeroMemory(t, sizeof(*t));
    t->Size = sizeof(*t);
    t->NumberOfRows = 0;
    *table = t;
    return ERROR_SUCCESS;
}

DWORD WINAPI GetUnicastIpAddressEntry(void *row) {
    (void)row;
    return ERROR_NO_DATA;
}

DWORD WINAPI GetIfEntry2Ex(ULONG level, void *row) {
    (void)level;
    (void)row;
    return ERROR_NO_DATA;
}

DWORD WINAPI GetBestInterfaceEx(struct sockaddr *sockaddr, PDWORD index) {
    (void)sockaddr;
    *index = 12;
    return ERROR_SUCCESS;
}

DWORD WINAPI FreeMibTable(void *table) {
    if (table != NULL) {
        HeapFree(GetProcessHeap(), 0, table);
    }
    return ERROR_SUCCESS;
}

// Wine's own stack asks for this one (ws2_32's address change hook); the
// proof never waits on it, so it is simply completed at once.
DWORD WINAPI NotifyAddrChange(PHANDLE handle, LPOVERLAPPED overlapped) {
    (void)overlapped;
    *(HANDLE *)handle = (HANDLE)4;
    return ERROR_SUCCESS;
}

// The single-row lookups the monitor makes per interface: index and LUID of
// the one adapter the list above describes.
DWORD WINAPI GetIpInterfaceEntry(void *row) {
    ZeroMemory(row, 256);
    *(UINT *)row = 2;                            /* AF_INET */
    *(ULONGLONG *)((BYTE *)row + 8) = 12;        /* interface LUID */
    *(UINT *)((BYTE *)row + 16) = 12;            /* interface index */
    return ERROR_SUCCESS;
}

DWORD WINAPI GetIfEntry2(void *row) {
    ZeroMemory(row, 256);
    *(DWORD *)row = 12;                         /* IfIndex */
    *(ULONGLONG *)((BYTE *)row + 8) = 12;       /* InterfaceLuid */
    return ERROR_SUCCESS;
}

DWORD WINAPI GetIfEntry(PMIB_IFROW row) {
    ZeroMemory(row, 128);
    *(DWORD *)row = 12;                          /* ifIndex */
    return ERROR_SUCCESS;
}

static IP_ADAPTER_ADDRESSES_LH fabricated[2];
static IP_ADAPTER_UNICAST_ADDRESS_LH unicast_v4;
static SOCKADDR_IN v4_addr;
static SOCKADDR_IN loop_addr;
static char adapter_name[] = "\\DEVICE\\NPF_{RHYDESK-PROOF}";
static char loop_name[] = "\\DEVICE\\NPF_{RHYDESK-LOOPBACK}";
static wchar_t desc_w[] = { 'r', 'h', 'Y', 'd', 'e', 's', 'k', ' ', 'p', 'r', 'o', 'o', 'f', 0 };
static wchar_t friendly_w[] = { 'E', 't', 'h', 'e', 'r', 'n', 'e', 't', 0 };

ULONG WINAPI GetAdaptersAddresses(ULONG family, ULONG flags, PVOID reserved,
                                  PIP_ADAPTER_ADDRESSES_LH buf, PULONG size) {
    (void)flags;
    (void)reserved;

    v4_addr.sin_family = AF_INET;
    v4_addr.sin_addr.s_addr = htonl(0x0A00020Fu); /* 10.0.2.15 */
    loop_addr.sin_family = AF_INET;
    loop_addr.sin_addr.s_addr = htonl(0x7F000001u);

    ZeroMemory(&unicast_v4, sizeof(unicast_v4));
    unicast_v4.Length = sizeof(SOCKADDR_IN);
    unicast_v4.OnLinkPrefixLength = 24;
    unicast_v4.Address.lpSockaddr = (SOCKADDR *)&v4_addr;

    ZeroMemory(&fabricated[0], sizeof(fabricated[0]));
    ZeroMemory(&fabricated[1], sizeof(fabricated[1]));

    fabricated[0].Length = sizeof(fabricated[0]);
    fabricated[0].IfIndex = 12;
    fabricated[0].Next = NULL;
    fabricated[0].AdapterName = adapter_name;
    fabricated[0].FirstUnicastAddress = &unicast_v4;
    fabricated[0].Description = desc_w;
    fabricated[0].FriendlyName = friendly_w;
    fabricated[0].PhysicalAddressLength = 6;
    fabricated[0].PhysicalAddress[0] = 0x02;
    fabricated[0].PhysicalAddress[1] = 0x11;
    fabricated[0].PhysicalAddress[2] = 0x22;
    fabricated[0].PhysicalAddress[3] = 0x33;
    fabricated[0].PhysicalAddress[4] = 0x44;
    fabricated[0].PhysicalAddress[5] = 0x55;
    fabricated[0].Flags = 0x08; /* IPV4_ENABLED | DHCP_ENABLED bits netmon reads */
    fabricated[0].Mtu = 1500;
    fabricated[0].IfType = 24;
    fabricated[0].OperStatus = IfOperStatusUp;
    fabricated[0].Luid.Value = 12;

    fabricated[1].Length = sizeof(fabricated[1]);
    fabricated[1].IfIndex = 1;
    fabricated[1].Next = NULL;
    fabricated[1].AdapterName = loop_name;
    fabricated[1].Description = desc_w;
    fabricated[1].FriendlyName = friendly_w;
    fabricated[1].Mtu = 65536;
    fabricated[1].IfType = 24;
    fabricated[1].OperStatus = IfOperStatusUp;
    fabricated[1].Luid.Value = 1;

    ULONG needed = sizeof(fabricated);
    if (buf == NULL || *size < needed) {
        *size = needed;
        return ERROR_BUFFER_OVERFLOW;
    }
    *size = needed;
    *buf = fabricated[0];
    buf->Next = &fabricated[1];
    return ERROR_SUCCESS;
}