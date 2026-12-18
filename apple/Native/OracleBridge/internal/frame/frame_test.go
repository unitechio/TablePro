package frame

import (
	"bytes"
	"errors"
	"testing"
)

func TestFrameRoundTrip(t *testing.T) {
	var buffer bytes.Buffer
	want := Frame{ID: 42, Code: 3, Body: []byte(`{"sql":"SELECT 1 FROM DUAL"}`)}
	if err := Write(&buffer, want); err != nil {
		t.Fatalf("writing failed: %v", err)
	}
	// Header is u32 length, u64 id, u8 code, all big-endian.
	raw := buffer.Bytes()
	if raw[3] != byte(len(want.Body)) || raw[11] != 42 || raw[12] != 3 {
		t.Fatalf("header bytes are %v", raw[:HeaderSize])
	}
	got, err := Read(&buffer, MaxBodyLength)
	if err != nil {
		t.Fatalf("reading failed: %v", err)
	}
	if got.ID != want.ID || got.Code != want.Code || !bytes.Equal(got.Body, want.Body) {
		t.Fatalf("frame is %+v, want %+v", got, want)
	}
}

func TestFrameRejectsOversizedBody(t *testing.T) {
	var buffer bytes.Buffer
	if err := Write(&buffer, Frame{ID: 1, Code: 1, Body: []byte("12345")}); err != nil {
		t.Fatalf("writing failed: %v", err)
	}
	if _, err := Read(&buffer, 4); !errors.Is(err, ErrBodyTooLarge) {
		t.Fatalf("reading answered %v, want ErrBodyTooLarge", err)
	}
}

func TestFrameShortStream(t *testing.T) {
	if _, err := Read(bytes.NewReader([]byte{0, 0, 1}), MaxBodyLength); !errors.Is(err, ErrShortHeader) {
		t.Fatalf("short header answered %v", err)
	}
}
