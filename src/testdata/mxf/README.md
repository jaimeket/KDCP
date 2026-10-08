# MXF test fixtures

- `asdcplib_encrypted_frame0.esv`: the encrypted source value (IV + check value + ciphertext)
  of frame 1 of a SMPTE JPEG2000 track file made with asdcplib 2.13.3:
  `asdcp-wrap -L -p 24 -k 00112233445566778899aabbccddeeff -j 33333333-3333-4333-8333-333333333333 -a 44444444-4444-4444-8444-444444444444 <j2c dir> out.mxf`.
  Plaintext is a 13 575-byte codestream. asdcplib's MIC for it (sequence 1) is
  `58dd517e5b7b5a7aeee12b657e8d8261096fbb1c`. Used to cross-check our decryption, MIC-key
  derivation and HMAC against the reference implementation. Test key only.
