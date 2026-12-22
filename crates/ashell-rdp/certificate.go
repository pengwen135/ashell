package main

import (
	"bytes"
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"net"
	"strings"
	"time"
	"unicode"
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

// Hostname errors may precede path building. Repeat full server verification
// without the endpoint name. A leaf used as its own root needs an explicit
// signature check because Verify does not check trust anchor signatures.
func ipPinAllowed(cert *x509.Certificate, opts x509.VerifyOptions) bool {
	for _, field := range []string{cert.Subject.String(), cert.Issuer.String()} {
		if strings.TrimSpace(field) == "" || strings.IndexFunc(field, unicode.IsControl) >= 0 {
			return false
		}
	}
	if net.ParseIP(opts.DNSName) == nil || cert.VerifyHostname(opts.DNSName) == nil || cert.IsCA ||
		(cert.KeyUsage != 0 && cert.KeyUsage&(x509.KeyUsageDigitalSignature|x509.KeyUsageKeyEncipherment|x509.KeyUsageKeyAgreement) == 0) {
		return false
	}
	opts.DNSName = ""
	opts.KeyUsages = []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth}
	opts.CurrentTime = time.Now()
	if opts.CurrentTime.Before(cert.NotBefore) || !opts.CurrentTime.Before(cert.NotAfter) {
		return false
	}
	self := bytes.Equal(cert.RawSubject, cert.RawIssuer)
	if self && cert.CheckSignature(cert.SignatureAlgorithm, cert.RawTBSCertificate, cert.Signature) != nil {
		return false
	}
	_, err := cert.Verify(opts)
	var unknown x509.UnknownAuthorityError
	if self && errors.As(err, &unknown) {
		opts.Roots = x509.NewCertPool()
		opts.Roots.AddCert(cert)
		_, err = cert.Verify(opts)
	}
	return err == nil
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
	nameMismatch := cert.VerifyHostname(host) != nil
	ipMismatch := net.ParseIP(host) != nil && nameMismatch
	// A platform-specific name match must not silently become a normal IP pin.
	eligible := err == nil && !ipMismatch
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
		if !ipMismatch && errors.As(err, &unknown) && bytes.Equal(cert.RawSubject, cert.RawIssuer) &&
			cert.CheckSignature(cert.SignatureAlgorithm, cert.RawTBSCertificate, cert.Signature) == nil {
			local := opts
			local.Roots = x509.NewCertPool()
			local.Roots.AddCert(cert)
			_, checkErr := cert.Verify(local)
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
		case nameMismatch:
			reason = "name"
			if ipPinAllowed(cert, opts) {
				p["ipPinEligible"] = true
			}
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
	if legacy {
		delete(p, "ipPinEligible")
	}
	if mismatch || legacy {
		p["pinEligible"] = false
		if mismatch && p["pinReason"] != "time" {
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
