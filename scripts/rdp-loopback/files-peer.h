/* Included only by the AT-07 peer, in place of the small drive callbacks.
 * One outstanding request. All wire paths are fixed fixture constants.
 * Peer-local files are outside the redirected tree. */
static const char* const dirs[] = {
    "\\下载\\项目", "\\下载\\项目\\甲", "\\下载\\项目\\乙",
    "\\下载\\项目\\乙\\深层", "\\下载\\项目\\空目录"
};
static const struct { const char* path; UINT32 size; } files[] = {
    { "\\上传\\from-client.bin", 20 },
    { "\\上传\\项目\\甲\\空文件.bin", 0 },
    { "\\上传\\项目\\甲\\同名.bin", 257 },
    { "\\上传\\项目\\乙\\同名.bin", 4099 },
    { "\\上传\\项目\\乙\\深层\\大文件.bin", 8388731 },
    { "\\下载\\from-server.bin", 20 },
    { "\\下载\\项目\\甲\\空文件.bin", 0 },
    { "\\下载\\项目\\甲\\同名.bin", 257 },
    { "\\下载\\项目\\乙\\同名.bin", 4099 },
    { "\\下载\\项目\\乙\\深层\\大文件.bin", 8388731 },
};
static UINT32 index_io, dir_index, position_io, pending_io, calls;
static char block[65536];
static FILE* local;

static void failure(const char* stage, UINT32 status)
{
    printf("FAIL_IO %s %u %u %08x\n", stage, index_io, position_io, status);
}

static UINT next_file(RdpdrServerContext* c)
{
    if (writing && dir_index < ARRAYSIZE(dirs))
        return c->DriveCreateDirectory(c, c, dev_id, dirs[dir_index]);
    return c->DriveOpenFile(c, c, dev_id, files[index_io].path,
        writing ? GENERIC_WRITE : GENERIC_READ, writing ? FILE_CREATE : FILE_OPEN);
}

static void created(RdpdrServerContext* c, void* data, UINT32 status)
{
    if (status) { failure("mkdir", status); return; }
    dir_index++;
    UINT rc = next_file(c);
    if (rc) failure("next", rc);
}

static UINT attached(RdpdrServerContext* c, const RdpdrDevice* d)
{
    if (_strnicmp(d->PreferredDosName, "AShell", 7)) return ERROR_INVALID_DATA;
    puts("DRIVE_READY");
    dev_id = d->DeviceId;
    c->OnDriveCreateDirectoryComplete = created;
    return next_file(c);
}

static void issue(RdpdrServerContext* c)
{
    UINT rc;
    UINT32 left = files[index_io].size - position_io;
    pending_io = left > sizeof(block) ? sizeof(block) : left;
    if (writing) {
        if (fread(block, 1, pending_io, local) != pending_io) { failure("source", 0); return; }
        /* Include a real zero-byte write for the empty file. */
        rc = c->DriveWriteFile(c, c, dev_id, file_id, block, pending_io, position_io);
    } else {
        /* Require an EOF response even for a zero-byte source. */
        rc = c->DriveReadFile(c, c, dev_id, file_id, pending_io ? pending_io : 1, position_io);
    }
    if (rc) failure("request", rc);
}

static void opened(RdpdrServerContext* c, void* data, UINT32 status, UINT32 device, UINT32 file)
{
    if (status || device != dev_id) { failure("open", status); return; }
    char name[32];
    snprintf(name, sizeof(name), "peer-%u.bin", index_io);
    local = fopen(name, writing ? "rb" : "wb");
    if (!local) { failure("local", 0); return; }
    file_id = file;
    position_io = calls = 0;
    issue(c);
}

static void finish_file(RdpdrServerContext* c)
{
    if (fclose(local)) { failure("flush", 0); return; }
    local = NULL;
    UINT rc = c->DriveCloseFile(c, c, dev_id, file_id);
    if (rc) failure("close", rc);
}

static void received(RdpdrServerContext* c, void* data, UINT32 status, const char* buf, UINT32 len)
{
    if (status || writing || len != pending_io || (len && !buf)) {
        failure("read", status); return;
    }
    calls++;
    if (!len) { finish_file(c); return; }
    if (fwrite(buf, 1, len, local) != len) { failure("capture", 0); return; }
    position_io += len;
    issue(c);
}

static void sent(RdpdrServerContext* c, void* data, UINT32 status, UINT32 len)
{
    if (status || !writing || len != pending_io) { failure("write", status); return; }
    calls++;
    position_io += len;
    if (position_io == files[index_io].size) finish_file(c);
    else issue(c);
}

static void closed(RdpdrServerContext* c, void* data, UINT32 status)
{
    if (status) { failure("closed", status); return; }
    printf("IO_DONE %u %u %u\n", index_io, position_io, calls);
    index_io++;
    if (index_io == ARRAYSIZE(files)) { puts("FILE_OUT"); return; }
    if (index_io == ARRAYSIZE(files)/2) { puts("FILE_IN"); writing = 1; }
    UINT rc = next_file(c);
    if (rc) failure("next", rc);
}
