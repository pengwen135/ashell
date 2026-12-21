package main

import (
	"encoding/base64"
	"encoding/json"
	"strings"
)

const (
	mappingMaxRead     = 64 << 10
	mappingMaxBytes    = 4 << 30
	mappingMaxHandles  = 128
	mappingMaxEntries  = 65536
	mappingMaxRequests = 131072
)

type mappingGrant struct {
	Version    uint32 `json:"version"`
	Epoch      uint32 `json:"epoch"`
	Mode       string `json:"mode"`
	RemoteName string `json:"remoteName"`
	WriteScope string `json:"writeScope,omitempty"`
}

func (g mappingGrant) valid() bool {
	return g.Epoch != 0 && g.RemoteName == "AShellDir" && ((g.Version == 1 && g.Mode == "readOnly" && g.WriteScope == "") || g.creates())
}

const createScope = "createFiles"

func (g mappingGrant) creates() bool {
	return g.Version == 2 && g.Mode == "readWrite" && g.WriteScope == createScope
}

type mappingMeta struct {
	directory      bool
	size, modified uint64
}

type mappingResult struct {
	epoch, request, handle  uint32
	op, status, name, scope string
	meta                    mappingMeta
	data                    []byte
	revoke                  bool
}

func mappingName(s string) bool {
	if !safeClipName(s) {
		return false
	}
	lower := strings.ToLower(s)
	switch lower {
	case "device", "globalroot", "dosdevices", "global??", "pipe", "mailslot":
		return false
	}
	if strings.HasPrefix(lower, "volume{") {
		return false
	}
	for _, suffix := range []string{".scf", ".website", ".library-ms", ".search-ms", ".appref-ms", ".desktop", ".directory"} {
		if strings.HasSuffix(lower, suffix) {
			return false
		}
	}
	return true
}

func parseMappingResult(kind string, p []byte) (*mappingResult, error) {
	if len(p) > 96<<10 {
		return nil, invalid
	}
	r := new(mappingResult)
	keys := map[string]any{"epoch": &r.epoch}
	var schema struct {
		Op, Status string
		WriteScope json.RawMessage
	}
	if json.Unmarshal(p, &schema) != nil {
		return nil, invalid
	}
	if schema.WriteScope != nil {
		keys["writeScope"] = &r.scope
		if json.Unmarshal(schema.WriteScope, &r.scope) != nil || r.scope != createScope {
			return nil, invalid
		}
	}
	if kind == "directoryMappingRevoke" {
		if fields(p, keys, nil) != nil || r.epoch == 0 {
			return nil, invalid
		}
		r.revoke = true
		return r, nil
	}
	// This first pass only chooses a schema. fields re-decodes the entire
	// object with exact case, required types and duplicate-key rejection.
	if kind != "directoryMappingResult" {
		return nil, invalid
	}
	keys["requestId"], keys["handle"], keys["op"], keys["status"] = &r.request, &r.handle, &r.op, &r.status
	var data string
	switch schema.Op {
	case "open", "stat", "list":
		if schema.Status == "ok" {
			keys["directory"], keys["size"], keys["modifiedMs"] = &r.meta.directory, &r.meta.size, &r.meta.modified
			if schema.Op == "list" {
				keys["name"] = &r.name
			}
		}
	case "read":
		if schema.Status == "ok" {
			keys["data"] = &data
		}
	case "create", "write", "allocate", "expect", "finish", "abort":
		if r.scope != createScope {
			return nil, invalid
		}
	case "close":
	default:
		return nil, invalid
	}
	switch schema.Status {
	case "ok", "denied", "notFound", "changed", "limit", "io":
	case "conflict":
		if r.scope != createScope || (schema.Op != "create" && schema.Op != "finish") {
			return nil, invalid
		}
	case "unconfirmed":
		if r.scope != createScope || schema.Op != "finish" {
			return nil, invalid
		}
	case "end":
		if schema.Op != "list" {
			return nil, invalid
		}
	default:
		return nil, invalid
	}
	if fields(p, keys, nil) != nil || r.op != schema.Op || r.status != schema.Status ||
		r.epoch == 0 || r.request == 0 || r.request > mappingMaxRequests || r.handle == 0 ||
		r.meta.size > mappingMaxBytes || r.meta.directory && r.meta.size != 0 ||
		r.meta.modified > 253402300799999 || r.op == "list" && r.status == "ok" && !mappingName(r.name) {
		return nil, invalid
	}
	if r.op == "read" && r.status == "ok" {
		if len(data) > base64.StdEncoding.EncodedLen(mappingMaxRead) {
			return nil, invalid
		}
		b, err := base64.StdEncoding.Strict().DecodeString(data)
		if err != nil || len(b) > mappingMaxRead || base64.StdEncoding.EncodeToString(b) != data {
			clear(b)
			return nil, invalid
		}
		r.data = b
	}
	return r, nil
}
