#ifndef LIB_WBBRTC_RTC_RTP_PARAMETERS_HXX
#define LIB_WBBRTC_RTC_RTP_PARAMETERS_HXX

#include "base/refcount.h"
#include "base/scoped_ref_ptr.h"
#include "rtc_types.h"

namespace libwebrtc {

enum class RTCRtpTransceiverDirection {
  kSendRecv,
  kSendOnly,
  kRecvOnly,
  kInactive,
  kStopped,
};

enum class RTCFecMechanism {
  RED,
  RED_AND_ULPFEC,
  FLEXFEC,
};

enum class RTCRtcpFeedbackType {
  CCM,
  LNTF,
  NACK,
  REMB,
  TRANSPORT_CC,
};

enum class RTCRtcpFeedbackMessageType {
  GENERIC_NACK,
  PLI,
  FIR,
};

enum class RTCDtxStatus {
  DISABLED,
  ENABLED,
};

enum class RTCDegradationPreference {
  DISABLED,
  MAINTAIN_FRAMERATE,
  MAINTAIN_RESOLUTION,
  BALANCED,
  MAINTAIN_FRAMERATE_AND_RESOLUTION,
};

class RTCRtcpFeedback : public RefCountInterface {
  virtual RTCRtcpFeedbackType type() = 0;
  virtual void set_type(RTCRtcpFeedbackType value) = 0;

  virtual RTCRtcpFeedbackMessageType message_type() = 0;
  virtual void set_message_type(RTCRtcpFeedbackMessageType value) = 0;

  virtual bool operator==(scoped_refptr<RTCRtcpFeedback> o) = 0;
  virtual bool operator!=(scoped_refptr<RTCRtcpFeedback> o) = 0;
};

class RTCRtpExtension : public RefCountInterface {
 public:
  enum RTCFilter {
    kDiscardEncryptedExtension,
    kPreferEncryptedExtension,
    kRequireEncryptedExtension,
  };

  virtual const string ToString() const = 0;
  virtual bool operator==(scoped_refptr<RTCRtpExtension> o) const = 0;

  virtual const string uri() = 0;
  virtual void set_uri(const string uri) = 0;

  virtual int id() = 0;
  virtual void set_id(int value) = 0;

  virtual bool encrypt() = 0;
  virtual void set_encrypt(bool value) = 0;
};

class RtpFecParameters : public RefCountInterface {
  virtual uint32_t ssrc() = 0;
  virtual void set_ssrc(uint32_t value) = 0;

  virtual RTCFecMechanism mechanism() = 0;
  virtual void set_mechanism(RTCFecMechanism value) = 0;

  virtual bool operator==(const RtpFecParameters& o) const = 0;
  virtual bool operator!=(const RtpFecParameters& o) const = 0;
};

class RTCRtpRtxParameters : public RefCountInterface {
  virtual uint32_t ssrc() = 0;
  virtual void set_ssrc(uint32_t value) = 0;

  virtual bool operator==(scoped_refptr<RTCRtpRtxParameters> o) const = 0;

  virtual bool operator!=(scoped_refptr<RTCRtpRtxParameters> o) const = 0;
};

class RTCRtpCodecParameters : public RefCountInterface {
 public:
  virtual const string mime_type() const = 0;

  virtual const string name() = 0;
  virtual void set_name(const string name) = 0;

  virtual RTCMediaType kind() = 0;
  virtual void set_kind(RTCMediaType value) = 0;

  virtual int payload_type() = 0;
  virtual void set_payload_type(int value) = 0;

  virtual int clock_rate() = 0;
  virtual void set_clock_rate(int value) = 0;

  virtual int num_channels() = 0;
  virtual void set_num_channels(int value) = 0;

  virtual int max_ptime() = 0;
  virtual void set_max_ptime(int value) = 0;

  virtual int ptime() = 0;
  virtual void set_ptime(int value) = 0;

  virtual const vector<scoped_refptr<RTCRtcpFeedback>> rtcp_feedback() = 0;
  virtual void set_rtcp_feedback(
      const vector<scoped_refptr<RTCRtcpFeedback>> feecbacks) = 0;

  virtual const vector<std::pair<string, string>> parameters() = 0;
  virtual void set_parameters(const map<string, string> parameters) = 0;

  virtual bool operator==(scoped_refptr<RTCRtpCodecParameters> o) = 0;
  virtual bool operator!=(scoped_refptr<RTCRtpCodecParameters> o) = 0;

 protected:
  virtual ~RTCRtpCodecParameters() {}
};

class RTCRtcpParameters : public RefCountInterface {
 public:
  virtual uint32_t ssrc() = 0;
  virtual void set_ssrc(uint32_t value) = 0;

  virtual const string cname() = 0;
  virtual void set_cname(const string) = 0;

  virtual bool reduced_size() = 0;
  virtual void set_reduced_size(bool value) = 0;

  virtual bool mux() = 0;
  virtual void set_mux(bool value) = 0;

  virtual bool operator==(scoped_refptr<RTCRtcpParameters> o) const = 0;
  virtual bool operator!=(scoped_refptr<RTCRtcpParameters> o) const = 0;
};

enum class RTCPriority {
  kVeryLow,
  kLow,
  kMedium,
  kHigh,
};

class RTCRtpEncodingParameters : public RefCountInterface {
 public:
  LIB_WEBRTC_API static scoped_refptr<RTCRtpEncodingParameters> Create();

  virtual uint32_t ssrc() = 0;
  virtual void set_ssrc(uint32_t value) = 0;

  virtual double bitrate_priority() = 0;
  virtual void set_bitrate_priority(double value) = 0;

  virtual RTCPriority network_priority() = 0;
  virtual void set_network_priority(RTCPriority value) = 0;

  virtual int max_bitrate_bps() = 0;
  virtual void set_max_bitrate_bps(int value) = 0;

  virtual int min_bitrate_bps() = 0;
  virtual void set_min_bitrate_bps(int value) = 0;

  virtual double max_framerate() = 0;
  virtual void set_max_framerate(double value) = 0;

  virtual int num_temporal_layers() = 0;
  virtual void set_num_temporal_layers(int value) = 0;

  virtual double scale_resolution_down_by() = 0;
  virtual void set_scale_resolution_down_by(double value) = 0;

  virtual const string scalability_mode() = 0;
  virtual void set_scalability_mode(const string mode) = 0;

  virtual bool active() = 0;
  virtual void set_active(bool value) = 0;

  virtual const string rid() = 0;
  virtual void set_rid(const string rid) = 0;

  virtual bool adaptive_ptime() = 0;
  virtual void set_adaptive_ptime(bool value) = 0;

  virtual bool operator==(scoped_refptr<RTCRtpEncodingParameters> o) const = 0;
  virtual bool operator!=(scoped_refptr<RTCRtpEncodingParameters> o) const = 0;
};

// How a video sender decides how much forward error correction (FEC) to send.
// Mirrors webrtc::RtpFecProtection::Mode.
enum class RTCFecProtectionMode {
  // Protection is derived from the observed loss and RTT. This is the behavior
  // when no protection is set.
  kAdaptive,
  // protection_factor() is used regardless of loss and RTT.
  kFixed,
  // Adaptive, but never below protection_factor().
  kMinimum,
  // No FEC packets are sent even though FEC was negotiated.
  kDisabled,
};

// Non-standard, sender-wide FEC protection policy for a video sender. Mirrors
// webrtc::RtpFecProtection. It only takes effect when FEC was negotiated, e.g.
// FlexFEC with the WebRTC-FlexFEC-03 and WebRTC-FlexFEC-03-Advertised field
// trials enabled. Values are validated by RTCRtpSender::set_parameters().
class RTCRtpFecProtection : public RefCountInterface {
 public:
  // Creates an adaptive policy with a protection factor of 0.
  LIB_WEBRTC_API static scoped_refptr<RTCRtpFecProtection> Create();

  virtual RTCFecProtectionMode mode() = 0;
  virtual void set_mode(RTCFecProtectionMode value) = 0;

  // Number of FEC packets relative to media packets, in [0.0, 1.0]. Used by
  // kFixed and kMinimum. The rate is a request, not a cap: FEC packets are
  // rounded to whole packets per block, with at least one for any nonzero
  // factor.
  virtual double protection_factor() = 0;
  virtual void set_protection_factor(double value) = 0;

  // Protection factor for key frames, in [0.0, 1.0]. When unset,
  // key_frame_protection_factor() returns protection_factor().
  virtual bool has_key_frame_protection_factor() = 0;
  virtual double key_frame_protection_factor() = 0;
  virtual void set_key_frame_protection_factor(double value) = 0;
  virtual void clear_key_frame_protection_factor() = 0;

  // Maximum number of frames covered by one FEC block, in [1, 6]. When unset,
  // max_fec_frames() returns 0 and WebRTC picks the value for the mode.
  virtual bool has_max_fec_frames() = 0;
  virtual int max_fec_frames() = 0;
  virtual void set_max_fec_frames(int value) = 0;
  virtual void clear_max_fec_frames() = 0;

 protected:
  virtual ~RTCRtpFecProtection() {}
};

struct RTCRtpParameters : public RefCountInterface {
 public:
  // static scoped_refptr<RTCRtpParameters> Create();
  virtual const string transaction_id() = 0;
  virtual void set_transaction_id(const string id) = 0;

  virtual const string mid() = 0;
  virtual void set_mid(const string mid) = 0;

  virtual const vector<scoped_refptr<RTCRtpCodecParameters>> codecs() = 0;
  virtual void set_codecs(
      const vector<scoped_refptr<RTCRtpCodecParameters>> codecs) = 0;

  virtual const vector<scoped_refptr<RTCRtpExtension>> header_extensions() = 0;
  virtual void set_header_extensions(
      const vector<scoped_refptr<RTCRtpExtension>> header_extensions) = 0;

  virtual const vector<scoped_refptr<RTCRtpEncodingParameters>> encodings() = 0;
  virtual void set_encodings(
      const vector<scoped_refptr<RTCRtpEncodingParameters>> encodings) = 0;

  virtual scoped_refptr<RTCRtcpParameters> rtcp_parameters() = 0;
  virtual void set_rtcp_parameters(
      scoped_refptr<RTCRtcpParameters> rtcp_parameters) = 0;

  virtual RTCDegradationPreference GetDegradationPreference() = 0;
  virtual void SetDegradationPreference(RTCDegradationPreference value) = 0;

  virtual bool operator==(scoped_refptr<RTCRtpParameters> o) const = 0;
  virtual bool operator!=(scoped_refptr<RTCRtpParameters> o) const = 0;

  // Returns a copy of the sender's FEC protection policy, or nullptr when none
  // is set. Changes to the copy take effect only through
  // set_fec_protection() followed by RTCRtpSender::set_parameters().
  virtual scoped_refptr<RTCRtpFecProtection> fec_protection() = 0;
  // Sets the FEC protection policy; nullptr restores the adaptive default.
  virtual void set_fec_protection(scoped_refptr<RTCRtpFecProtection> value) = 0;
};

}  // namespace libwebrtc
#endif  // LIB_WBBRTC_RTC_RTP_PARAMETERS_HXX