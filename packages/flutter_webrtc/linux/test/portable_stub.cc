// The out-of-line members of libwebrtc's portable::string, which the real
// library provides; the native tests link without libwebrtc.
#include "base/portable.h"

namespace portable {

string::string() : m_dynamic(0), m_length(0) { m_buf[0] = 0; }

void string::init(const char* str, size_t len) {
  m_length = len;
  if (len < PORTABLE_STRING_BUF_SIZE) {
    std::memcpy(m_buf, str, len);
    m_buf[len] = 0;
    m_dynamic = 0;
  } else {
    m_dynamic = new char[len + 1];
    std::memcpy(m_dynamic, str, len);
    m_dynamic[len] = 0;
  }
}

void string::destroy() {
  delete[] m_dynamic;
  m_dynamic = 0;
}

string::~string() { destroy(); }

}  // namespace portable
