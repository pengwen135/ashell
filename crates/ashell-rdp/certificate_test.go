package main

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"encoding/pem"
	"fmt"
	"math/big"
	"net"
	"testing"
	"time"
)

func TestCertificateConsent(t *testing.T) {
	key, e := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if e != nil {
		t.Fatal(e)
	}
	now := time.Now()
	cert := &x509.Certificate{SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "test.invalid"}, DNSNames: []string{"test.invalid"}, NotBefore: now.Add(-time.Hour), NotAfter: now.Add(time.Hour)}
	der, e := x509.CreateCertificate(rand.Reader, cert, cert, &key.PublicKey, key)
	if e != nil {
		t.Fatal(e)
	}
	data := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	for _, mode := range []string{"accept", "deny", "cancel", "changed", "anomaly", "name"} {
		s := newSession(connect{Host: "test.invalid", Port: 3389})
		if s.verify(data, "else.invalid", 3389, false, false, false) || s.verify(nil, s.host, 3389, false, false, false) || s.verify(data, s.host, 3390, false, false, false) {
			t.Fatal("invalid endpoint or data")
		}
		result := make(chan bool, 1)
		go func() {
			result <- s.verify(data, s.host, s.port, mode == "changed", mode == "name", mode == "anomaly")
		}()
		select {
		case event := <-s.out:
			typ, p, e := envelope(event.event)
			var fields payload
			if typ != "certificate" || e != nil || json.Unmarshal(p, &fields) != nil || fields["fingerprint"] != fmt.Sprintf("%X", sha256.Sum256(der)) || fields["changed"] != (mode == "changed") ||
				fields["pinEligible"] != (mode != "anomaly" && mode != "name") || fields["validFrom"] != cert.NotBefore.UTC().Format(time.RFC3339) ||
				(mode == "name" && fields["pinReason"] != "name") || (mode == "anomaly" && fields["pinReason"] != "invalid") ||
				fields["validTo"] != cert.NotAfter.UTC().Format(time.RFC3339) {
				t.Fatal("certificate event")
			}
		case <-time.After(5 * time.Second):
			t.Fatal("no prompt")
		}
		if mode == "cancel" {
			s.cancel()
		} else {
			s.decision <- mode == "accept"
		}
		select {
		case accepted := <-result:
			if accepted != (mode == "accept") {
				t.Fatal(mode)
			}
		case <-time.After(time.Second):
			t.Fatal("decision timeout")
		}
		s.cancel()
	}
}

func TestCertificateUnknownIssuerCannotBeRemembered(t *testing.T) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	issuer := &x509.Certificate{Subject: pkix.Name{CommonName: "untrusted issuer"}, IsCA: true, BasicConstraintsValid: true}
	leaf := &x509.Certificate{SerialNumber: big.NewInt(3), Subject: pkix.Name{CommonName: "leaf.invalid"},
		DNSNames: []string{"leaf.invalid"}, NotBefore: now.Add(-time.Hour), NotAfter: now.Add(time.Hour)}
	der, err := x509.CreateCertificate(rand.Reader, leaf, issuer, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	p, err := certificateInfo(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}), "leaf.invalid", 3389)
	if err != nil || p["pinEligible"] != false || p["pinReason"] != "issuer" {
		t.Fatal("unknown issuer must require review", err)
	}
}

func TestCertificateIPPinRequiresOnlyNameMismatch(t *testing.T) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	for _, name := range []string{"no-san", "dns-san", "ipv6", "dns-target", "matching-ip", "expired", "future", "client-only", "sign-ca-only", "bad-signature", "unknown-issuer", "legacy"} {
		t.Run(name, func(t *testing.T) {
			host := "192.0.2.10"
			leaf := &x509.Certificate{
				SerialNumber: big.NewInt(11), Subject: pkix.Name{CommonName: "WIN-PC"},
				NotBefore: now.Add(-time.Hour), NotAfter: now.Add(time.Hour),
				ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
			}
			parent := leaf
			switch name {
			case "dns-san":
				leaf.DNSNames = []string{"WIN-PC"}
			case "ipv6":
				host = "2001:db8::10"
			case "dns-target":
				host = "other.invalid"
			case "matching-ip":
				leaf.IPAddresses = []net.IP{net.ParseIP(host)}
			case "expired":
				leaf.NotAfter = now.Add(-time.Minute)
			case "future":
				leaf.NotBefore = now.Add(time.Minute)
			case "client-only":
				leaf.ExtKeyUsage = []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}
			case "sign-ca-only":
				leaf.KeyUsage = x509.KeyUsageCertSign
			case "unknown-issuer":
				parent = &x509.Certificate{Subject: pkix.Name{CommonName: "unknown CA"}, IsCA: true, BasicConstraintsValid: true}
			}
			der, err := x509.CreateCertificate(rand.Reader, leaf, parent, &key.PublicKey, key)
			if err != nil {
				t.Fatal(err)
			}
			if name == "bad-signature" {
				der[len(der)-1] ^= 1
			}
			data := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
			if name == "legacy" {
				s := newSession(connect{Host: host, Port: 3389})
				defer s.cancel()
				done := make(chan bool, 1)
				go func() { done <- s.verify(data, host, 3389, false, true, true) }()
				select {
				case event := <-s.out:
					_, raw, err := envelope(event.event)
					var p payload
					if err != nil || json.Unmarshal(raw, &p) != nil || p["ipPinEligible"] != nil || p["pinEligible"] != false {
						t.Fatal("legacy exception")
					}
					s.decision <- false
					if <-done {
						t.Fatal("rejection ignored")
					}
				case <-time.After(time.Second):
					t.Fatal("missing prompt")
				}
				return
			}
			p, err := certificateInfo(data, host, 3389)
			switch name {
			case "no-san", "dns-san", "ipv6":
				if err != nil || p["ipPinEligible"] != true || p["pinEligible"] != false || p["pinReason"] != "name" ||
					p["fingerprint"] != fmt.Sprintf("%X", sha256.Sum256(der)) {
					t.Fatalf("unexpected IP prompt %v %v", p, err)
				}
			case "matching-ip":
				if err != nil || p["pinEligible"] != true || p["ipPinEligible"] != nil {
					t.Fatal("ordinary pin regression")
				}
			default:
				if _, ok := p["ipPinEligible"]; ok || p["pinEligible"] == true {
					t.Fatal("unsafe IP pin", p)
				}
			}
		})
	}
}

func TestCertificateIPPinTrustedPath(t *testing.T) {
	now := time.Now()
	makeKey := func() *ecdsa.PrivateKey {
		k, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
		if err != nil {
			t.Fatal(err)
		}
		return k
	}
	issue := func(c, parent *x509.Certificate, key, signer *ecdsa.PrivateKey) *x509.Certificate {
		der, err := x509.CreateCertificate(rand.Reader, c, parent, &key.PublicKey, signer)
		if err != nil {
			t.Fatal(err)
		}
		parsed, err := x509.ParseCertificate(der)
		if err != nil {
			t.Fatal(err)
		}
		return parsed
	}
	caKey, leafKey := makeKey(), makeKey()
	ca := &x509.Certificate{SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "fixture CA"},
		IsCA: true, BasicConstraintsValid: true, KeyUsage: x509.KeyUsageCertSign,
		NotBefore: now.Add(-time.Hour), NotAfter: now.Add(time.Hour)}
	ca = issue(ca, ca, caKey, caKey)
	leaf := &x509.Certificate{SerialNumber: big.NewInt(2), Subject: pkix.Name{CommonName: "WIN-PC"},
		NotBefore: ca.NotBefore, NotAfter: ca.NotAfter}
	opts := x509.VerifyOptions{DNSName: "192.0.2.10", Roots: x509.NewCertPool()}
	server := issue(leaf, ca, leafKey, caKey)
	if ipPinAllowed(server, opts) {
		t.Fatal("untrusted CA")
	}
	opts.Roots.AddCert(ca)
	if !ipPinAllowed(server, opts) {
		t.Fatal("valid signed server")
	}
	leaf.ExtKeyUsage = []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}
	if ipPinAllowed(issue(leaf, ca, leafKey, caKey), opts) {
		t.Fatal("wrong usage")
	}
}

func TestCertificatePinEligibility(t *testing.T) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal("test key")
	}
	now := time.Now().UTC()
	for _, test := range []string{"valid", "expired", "future", "wrong-name", "wrong-usage", "broken-signature", "malformed-chain", "broken-first-block"} {
		t.Run(test, func(t *testing.T) {
			cert := &x509.Certificate{SerialNumber: big.NewInt(2), Subject: pkix.Name{CommonName: "fixture.invalid"},
				DNSNames: []string{"fixture.invalid"}, NotBefore: now.Add(-time.Hour), NotAfter: now.Add(time.Hour)}
			switch test {
			case "expired":
				cert.NotAfter = now.Add(-time.Minute)
			case "future":
				cert.NotBefore = now.Add(time.Minute)
			case "wrong-name":
				cert.DNSNames = []string{"else.invalid"}
			case "wrong-usage":
				cert.ExtKeyUsage = []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}
			}
			der, e := x509.CreateCertificate(rand.Reader, cert, cert, &key.PublicKey, key)
			if e != nil {
				t.Fatal("test certificate")
			}
			if test == "broken-signature" {
				der[len(der)-1] ^= 1
			}
			data := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
			if test == "malformed-chain" {
				data = append(data, []byte("not a certificate")...)
			}
			if test == "broken-first-block" {
				data = append([]byte("-----BEGIN CERTIFICATE-----\nbad\n"), data...)
			}
			fields, e := certificateInfo(data, "fixture.invalid", 3389)
			want := map[string]string{"expired": "time", "future": "time", "wrong-name": "name", "broken-signature": "invalid"}
			if reason := want[test]; reason != "" && (e != nil || fields["pinReason"] != reason) {
				t.Fatalf("want %s, got %v", reason, fields["pinReason"])
			}
			if test == "valid" {
				if e != nil || fields["pinEligible"] != true {
					t.Fatal("valid self-signed leaf cannot be pinned")
				}
			} else if e == nil && fields["pinEligible"] != false {
				t.Fatal("unsafe automatic pin")
			}
		})
	}
}
