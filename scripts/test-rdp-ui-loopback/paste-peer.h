/* Synthetic CLIPRDR offer controlled by files in the private peer directory. */
static volatile LONG paste_chord_done;
static unsigned paste_offers;

static UINT list_received(CliprdrServerContext* c, const CLIPRDR_FORMAT_LIST* list)
{
    CLIPRDR_FORMAT_LIST_RESPONSE ack = {0};
    ack.common.msgType = CB_FORMAT_LIST_RESPONSE;
    ack.common.msgFlags = CB_RESPONSE_OK;
    if (!list->numFormats) {
        const UINT rc = c->ServerFormatListResponse(c, &ack);
        if (!rc) puts("CLIP_READY");
        return rc;
    }
    if (list->numFormats != 1 || list->formats[0].formatId != CF_UNICODETEXT)
        return ERROR_INVALID_DATA;

    char receipt[32];
    const unsigned offer = ++paste_offers;
    snprintf(receipt, sizeof(receipt), "receipt-%u", offer);
    printf("OFFER %u\n", offer);
    ULONGLONG deadline = GetTickCount64() + 7000;
    while (GetFileAttributesA(receipt) == INVALID_FILE_ATTRIBUTES) {
        if (GetTickCount64() >= deadline) return ERROR_TIMEOUT;
        Sleep(5);
    }
    if (offer == 2) ack.common.msgFlags = CB_RESPONSE_FAIL;
    printf("RECEIPT_%s %u\n", offer == 2 ? "FAIL" : "OK", offer);
    const UINT rc = c->ServerFormatListResponse(c, &ack);
    if (rc || offer != 1) return rc;

    deadline = GetTickCount64() + 2500;
    while (!InterlockedCompareExchange(&paste_chord_done, 0, 0)) {
        if (GetTickCount64() >= deadline) return ERROR_TIMEOUT;
        Sleep(5);
    }
    CLIPRDR_FORMAT_DATA_REQUEST request = {0};
    request.common.msgType = CB_FORMAT_DATA_REQUEST;
    request.requestedFormatId = CF_UNICODETEXT;
    return c->ServerFormatDataRequest(c, &request);
}

static UINT text_received(CliprdrServerContext* c, const CLIPRDR_FORMAT_DATA_RESPONSE* response)
{
    const WCHAR expected[] = {0x4e2d,0x6587,13,10,0x518d,0x4e00,0x884c,0xd83d,0xde00,0};
    if (!(response->common.msgFlags & CB_RESPONSE_OK) ||
        response->common.dataLen != sizeof(expected) || !response->requestedFormatData ||
        memcmp(response->requestedFormatData, expected, sizeof(expected)))
        return ERROR_INVALID_DATA;
    puts("VECTOR_OK");
    return CHANNEL_RC_OK;
}
