//go:build cgo && windows && (amd64 || arm64)

#define COBJMACROS
#include <windows.h>
#include <initguid.h>
#include <d3d11_4.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct ash_slot_gpu {
    HMODULE d3d, dxgi;
    ID3D11Device5* dev;
    ID3D11DeviceContext4* ctx;
    ID3D11Texture2D* tex;
    ID3D11Fence* fence;
    UINT width, height;
    UINT64 released;
} ash_slot_gpu;

void ash_gpu_close(ash_slot_gpu* p)
{
    if (!p) return;
    if (p->tex) ID3D11Texture2D_Release(p->tex);
    if (p->fence) ID3D11Fence_Release(p->fence);
    if (p->ctx) ID3D11DeviceContext4_Release(p->ctx);
    if (p->dev) ID3D11Device5_Release(p->dev);
    if (p->d3d) FreeLibrary(p->d3d);
    if (p->dxgi) FreeLibrary(p->dxgi);
    free(p);
}

ash_slot_gpu* ash_gpu_open(uintptr_t texture, uintptr_t fence, UINT64 luid, UINT w, UINT h, UINT* stage, HRESULT* status)
{
    ash_slot_gpu* p = calloc(1, sizeof(*p));
    IDXGIFactory1* factory = NULL;
    IDXGIAdapter1* a = NULL;
    ID3D11Device* device = NULL;
    ID3D11DeviceContext* ctx = NULL;
    ID3D11Resource* resource = NULL;
    BOOL ok = FALSE;
    *stage = 1;
    *status = E_FAIL;
    if (!p) goto done;
    p->dxgi = LoadLibraryExW(L"dxgi.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    p->d3d = LoadLibraryExW(L"d3d11.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!p->dxgi || !p->d3d) goto done;
    __typeof__(&CreateDXGIFactory1) create = (void*)GetProcAddress(p->dxgi, "CreateDXGIFactory1");
    __typeof__(&D3D11CreateDevice) open = (void*)GetProcAddress(p->d3d, "D3D11CreateDevice");
    if (!create || !open || FAILED(*status = create(&IID_IDXGIFactory1, (void**)&factory))) goto done;
    *stage = 2;
    for (UINT i = 0; i < 128; i++) {
        DXGI_ADAPTER_DESC1 desc;
        if (FAILED(*status = IDXGIFactory1_EnumAdapters1(factory, i, &a))) goto done;
        if (SUCCEEDED(IDXGIAdapter1_GetDesc1(a, &desc)) && !(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) &&
            (((UINT64)(UINT32)desc.AdapterLuid.HighPart << 32) | desc.AdapterLuid.LowPart) == luid) break;
        IDXGIAdapter1_Release(a);
        a = NULL;
    }
    if (!a) goto done;
    /* D3D12 exports a generic resource. Open that interface first, then
       require a real 2D texture and verify its complete layout below. */
    *stage = 3;
    if (FAILED(*status = open((IDXGIAdapter*)a, D3D_DRIVER_TYPE_UNKNOWN, NULL, 0, NULL, 0,
                              D3D11_SDK_VERSION, &device, NULL, &ctx)) ||
        FAILED(*status = ID3D11Device_QueryInterface(device, &IID_ID3D11Device5, (void**)&p->dev)) ||
        FAILED(*status = ID3D11DeviceContext_QueryInterface(ctx, &IID_ID3D11DeviceContext4, (void**)&p->ctx))) goto done;
    *stage = 4;
    if (FAILED(*status = ID3D11Device5_OpenSharedResource1(p->dev, (HANDLE)texture,
                                                           &IID_ID3D11Resource, (void**)&resource)))
    {
        /* Some runtimes require the concrete interface on open. This
         * retries only interface selection, before any write or signal. */
        if (*status != E_NOINTERFACE && *status != E_INVALIDARG) goto done;
        if (FAILED(*status = ID3D11Device5_OpenSharedResource1(p->dev, (HANDLE)texture,
                                                               &IID_ID3D11Texture2D, (void**)&p->tex))) goto done;
    }
    else
    {
        *stage = 5;
        if (FAILED(*status = ID3D11Resource_QueryInterface(resource, &IID_ID3D11Texture2D,
                                                          (void**)&p->tex))) goto done;
    }
    *stage = 6;
    if (FAILED(*status = ID3D11Device5_OpenSharedFence(p->dev, (HANDLE)fence,
                                                       &IID_ID3D11Fence, (void**)&p->fence))) goto done;
    *stage = 7;
    D3D11_TEXTURE2D_DESC d;
    ID3D11Texture2D_GetDesc(p->tex, &d);
    ok = d.Width == w && d.Height == h && d.MipLevels == 1 && d.ArraySize == 1 &&
         d.Format == DXGI_FORMAT_R8G8B8A8_UNORM && d.SampleDesc.Count == 1 && !d.SampleDesc.Quality &&
         d.Usage == D3D11_USAGE_DEFAULT && !d.CPUAccessFlags && !ID3D11Fence_GetCompletedValue(p->fence);
    if (!ok) *status = E_INVALIDARG;
    p->width = w;
    p->height = h;
done:
    CloseHandle((HANDLE)texture);
    CloseHandle((HANDLE)fence);
    if (resource) ID3D11Resource_Release(resource);
    if (ctx) ID3D11DeviceContext_Release(ctx);
    if (device) ID3D11Device_Release(device);
    if (a) IDXGIAdapter1_Release(a);
    if (factory) IDXGIFactory1_Release(factory);
    if (!ok) { ash_gpu_close(p); return NULL; }
    *stage = 0;
    return p;
}

// The host signals the even value *before* sharedRelease. Never block the
// FreeRDP input pump on a missing or advanced fence.
int ash_gpu_write(ash_slot_gpu* p, const BYTE* src, size_t len, UINT pitch, const UINT* rects, UINT n, UINT seq, UINT* stage, HRESULT* status)
{
    *stage = 8;
    *status = E_INVALIDARG;
    UINT64 value = 2ULL * seq - 1;
    if (!seq || value <= p->released || !n || n > 4096 ||
        ID3D11Fence_GetCompletedValue(p->fence) != p->released) return 0;
    *stage = 9;
    for (UINT i = 0; i < n; i++, rects += 6) {
        UINT x = rects[0], y = rects[1], w = rects[2], h = rects[3];
        if (!w || !h || x >= p->width || y >= p->height || w > p->width-x || h > p->height-y ||
            pitch < p->width*4 || pitch > (1u<<20)) return 0;
        size_t off = (size_t)y*pitch + x*4;
        if (off > len || (size_t)pitch*(h-1)+w*4 > len-off) return 0;
        D3D11_BOX box = { x,y,0,x+w,y+h,1 };
        ID3D11DeviceContext4_UpdateSubresource(p->ctx, (ID3D11Resource*)p->tex, 0, &box, src+off, pitch, 0);
    }
    *stage = 10;
    if (FAILED(*status = ID3D11DeviceContext4_Signal(p->ctx, p->fence, value))) return 0;
    ID3D11DeviceContext4_Flush(p->ctx);
    p->released = value + 1;
    *stage = 11;
    if (FAILED(*status = ID3D11Device5_GetDeviceRemovedReason(p->dev))) return 0;
    *stage = 0;
    return 1;
}
