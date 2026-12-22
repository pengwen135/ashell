package main

import (
	"bytes"
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"strings"
	"time"
)

// pem.Decode searches past invalid blocks. Isolate the first block so
// malformed input cannot be silently replaced by another leaf in the chain.
func nextCertificate(data []byte) (*x509.Certificate, []byte, error) {
	data = bytes.TrimSpace(data)
	const start, end = "-----BEGIN CERTIFICATE-----", "-----END CERTIFICATE-----"
	i := bytes.Index(data, []byte(end))
	if !bytes.HasPrefix(data, []byte(start)) || i < len(start) ||
		bytes.Contains(data[len(start):i], []byte("-----BEGIN")) {
		return nil, nil, invalid
	}
	i += len(end)
	block, rest := pem.Decode(data[:i])
	if block == nil || block.Type != "CERTIFICATE" || len(block.Headers) != 0 || len(rest) != 0 {
		return nil, nil, invalid
	}
	cert, err := x509.ParseCertificate(block.Bytes)
	if err != nil {
		return nil, nil, invalid
	}
	return cert, bytes.TrimSpace(data[i:]), nil
}

// FreeRDP's external certificate callback supplies the leaf first, then the
// presented chain. Do not use FreeRDP known_hosts or trust-on-first-use.
func certificateInfo(data []byte, host string, port int) (payload, error) {
	cert, chain, err := nextCertificate(data)
	if err != nil {
		return nil, invalid
	}
	pool := x509.NewCertPool()
	for len(chain) > 0 {
		parsed, remaining, err := nextCertificate(chain)
		if err != nil {
			return nil, invalid
		}
		pool.AddCert(parsed)
		chain = remaining
	}
	opts := x509.VerifyOptions{DNSName: host, Intermediates: pool}
	_, err = cert.Verify(opts)
	eligible := err == nil
	if err != nil {
		var unknown x509.UnknownAuthorityError
		var mismatch x509.HostnameError
		var validity x509.CertificateInvalidError
		// Only these trust failures can be resolved by a deliberate user decision.
		if !errors.As(err, &unknown) && !errors.As(err, &mismatch) &&
			!(errors.As(err, &validity) && validity.Reason == x509.Expired) {
			return nil, invalid
		}
		// A deliberate pin can replace an unknown root for a genuine
		// self-signed leaf. Recheck name, time, signature and server usage.
		if errors.As(err, &unknown) && bytes.Equal(cert.RawSubject, cert.RawIssuer) &&
			cert.CheckSignature(cert.SignatureAlgorithm, cert.RawTBSCertificate, cert.Signature) == nil {
			opts.Roots = x509.NewCertPool()
			opts.Roots.AddCert(cert)
			_, checkErr := cert.Verify(opts)
			eligible = checkErr == nil
		}
	}
	sum := sha256.Sum256(cert.Raw)
	fingerprint := strings.ToUpper(hex.EncodeToString(sum[:]))
	p := payload{
		"host": host, "port": port, "subject": cert.Subject.String(), "issuer": cert.Issuer.String(),
		"validFrom":   cert.NotBefore.UTC().Format(time.RFC3339),
		"validTo":     cert.NotAfter.UTC().Format(time.RFC3339),
		"pinEligible": eligible, "fingerprint": fingerprint, "changed": false,
	}
	if !eligible {
		reason := "issuer"
		var validity x509.CertificateInvalidError
		switch {
		case errors.As(err, &validity) && validity.Reason == x509.Expired,
			time.Now().Before(cert.NotBefore), !time.Now().Before(cert.NotAfter):
			reason = "time"
		case cert.VerifyHostname(host) != nil:
			reason = "name"
		case bytes.Equal(cert.RawSubject, cert.RawIssuer):
			reason = "invalid"
		}
		p["pinReason"] = reason
	}
	return p, nil
}
func (s *session) verify(data []byte, host string, port int, changed, mismatch, legacy bool) bool {
	s.failure = "RDP_CERTIFICATE_INVALID"
	if !strings.EqualFold(host, s.host) || port != s.port {
		return false
	}
	p, err := certificateInfo(data, s.host, s.port)
	if err != nil {
		return false
	}
	p["changed"] = changed
	if mismatch || legacy {
		p["pinEligible"] = false
		if mismatch {
			p["pinReason"] = "name"
		} else if p["pinReason"] == nil {
			p["pinReason"] = "invalid"
		}
	}
	// The parent owns all pins. Even a CA-valid replacement must pass the
	// parent's comparison. 'remember' never changes trust in this process.
	s.waiting.Store(true)
	defer s.waiting.Store(false)
	if !s.emit("certificate", p) {
		return false
	}
	select {
	case accepted := <-s.decision:
		if !accepted {
			s.failure = "RDP_CERTIFICATE_REJECTED"
			return false
		}
		s.failure = ""
		return true
	case <-s.ctx.Done():
		return false
	case <-time.After(120 * time.Second):
		s.failure = "RDP_CERTIFICATE_TIMEOUT"
		return false
	}
}
