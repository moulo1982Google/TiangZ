#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <thread>
#include <type_traits>
#include <utility>
#include <vector>

#include "tiangz/client/Binary.h"
#include "tiangz/client/Frame.h"
#include "tiangz/client/Protocol.h"
#include "tiangz/client/RpcSocket.h"
#include "tiangz/client/Transport.h"

namespace {

using tiangz::client::BinaryReader;
using tiangz::client::BinaryWriter;
using tiangz::client::Bytes;
using tiangz::client::IClientTransport;
using tiangz::client::PackFrame;
using tiangz::client::RpcDescriptor;
using tiangz::client::RpcSocket;
using tiangz::client::TransportCallbacks;

void Require(bool condition, const char* detail) {
  if (!condition) {
    std::fprintf(stderr, "[FAIL] %s\n", detail);
    std::exit(1);
  }
}

struct EchoRequest {
  std::optional<std::uint32_t> rpcId;
  std::string text;
};

struct EchoResponse {
  std::optional<std::uint32_t> rpcId;
  std::optional<std::uint32_t> error;
  std::optional<std::string> message;
  std::string text;
};

struct EchoCodec {
  static Bytes Encode(const EchoRequest& value) {
    BinaryWriter writer;
    writer.String(1, value.text);
    if (value.rpcId.has_value()) writer.UInt32(90, *value.rpcId, true);
    return std::move(writer).Finish();
  }

  static Bytes EncodeResponse(const EchoResponse& value) {
    BinaryWriter writer;
    writer.String(1, value.text);
    if (value.rpcId.has_value()) writer.UInt32(90, *value.rpcId, true);
    if (value.error.has_value()) writer.UInt32(91, *value.error, true);
    if (value.message.has_value()) writer.String(92, *value.message);
    return std::move(writer).Finish();
  }

  static EchoResponse Decode(const Bytes& payload) {
    BinaryReader reader(payload);
    EchoResponse out;
    while (!reader.Eof()) {
      const auto tag = reader.Tag();
      if (tag.fieldNo == 1 && tag.wireType == 2) {
        out.text = reader.String();
      } else if (tag.fieldNo == 90 && tag.wireType == 0) {
        out.rpcId = reader.UInt32();
      } else if (tag.fieldNo == 91 && tag.wireType == 0) {
        out.error = reader.UInt32();
      } else if (tag.fieldNo == 92 && tag.wireType == 2) {
        out.message = reader.String();
      } else {
        reader.Skip(tag.wireType);
      }
    }
    return out;
  }
};

constexpr RpcDescriptor<EchoRequest, EchoResponse, EchoCodec, EchoCodec> kEchoRpc{
    "Echo", 101, 102};

class MockTransport final : public IClientTransport {
 public:
  std::function<bool(const Bytes&)> onSend = [](const Bytes&) { return true; };
  std::function<void()> onClose = []() {};

  void SetCallbacks(TransportCallbacks callbacks) override { callbacks_ = std::move(callbacks); }

  void Connect() override {
    connected_ = true;
    if (callbacks_.onConnected) callbacks_.onConnected();
  }

  bool Send(const Bytes& frame) override { return onSend(frame); }

  void Close() override {
    connected_ = false;
    onClose();
  }

  [[nodiscard]] bool IsConnected() const override { return connected_; }

  void PushInboundFrame(Bytes frame) {
    if (callbacks_.onFrame) callbacks_.onFrame(std::move(frame));
  }

 private:
  TransportCallbacks callbacks_;
  bool connected_ = false;
};

void TestTP04SyncSendFailureRevokesPendingOnce() {
  auto raw = std::make_unique<MockTransport>();
  auto* transport = raw.get();
  RpcSocket socket(std::move(raw));
  socket.Connect();
  socket.Update();
  Require(socket.IsConnected(), "T-P0-4 socket should be connected");

  // 1) transport->Send 抛异常：必须立即移除 pending_，后续 Close 不得再触发 reject。
  int throwRejects = 0;
  transport->onSend = [](const Bytes&) -> bool {
    throw std::runtime_error("native send threw");
  };
  bool caught = false;
  try {
    socket.Call(
        kEchoRpc,
        EchoRequest{std::nullopt, "boom"},
        [](EchoResponse) {},
        [&throwRejects](const std::string&) { ++throwRejects; });
  } catch (const std::runtime_error& err) {
    caught = std::string(err.what()) == "native send threw";
  }
  Require(caught, "T-P0-4 Call must propagate synchronous Send exception");
  Require(throwRejects == 0, "T-P0-4 throwing Send must not invoke reject before rethrowing");

  // 2) transport->Send 返回 false：只同步结算一次 reject，后续 Close 不得二次结算。
  std::vector<std::string> falseRejects;
  transport->onSend = [](const Bytes&) { return false; };
  const auto rejectedId = socket.Call(
      kEchoRpc,
      EchoRequest{std::nullopt, "reject-send"},
      [](EchoResponse) {},
      [&falseRejects](const std::string& reason) { falseRejects.push_back(reason); });
  Require(rejectedId == 2U, "T-P0-4 second call allocates next rpcId");
  Require(falseRejects.size() == 1U, "T-P0-4 false Send settles reject once");

  // 迟到伪造回包与显式关闭均不得再次触发已撤销请求的回调。
  transport->PushInboundFrame(
      PackFrame(102, EchoCodec::EncodeResponse(EchoResponse{1U, 0U, std::nullopt, "late1"})));
  transport->PushInboundFrame(
      PackFrame(102, EchoCodec::EncodeResponse(EchoResponse{2U, 0U, std::nullopt, "late2"})));
  socket.Update();
  socket.Close();
  Require(throwRejects == 0, "T-P0-4 Close must not fire reject for Send-throw call");
  Require(falseRejects.size() == 1U, "T-P0-4 Close must not double-fire reject for false-Send call");
  std::printf("[PASS] T-P0-4: C++ RpcSocket revokes pending immediately on sync Send throw/false without double settlement\n");
}

void TestTP18SuccessCallbackThrowIsolatedFromDecodeFailure() {
  auto raw = std::make_unique<MockTransport>();
  auto* transport = raw.get();
  RpcSocket socket(std::move(raw));
  std::vector<std::string> socketErrors;
  socket.SetErrorHandler([&socketErrors](std::string err) { socketErrors.push_back(std::move(err)); });
  socket.Connect();
  socket.Update();

  int successCount = 0;
  int rejectCount = 0;
  const auto rpc1 = socket.Call(
      kEchoRpc,
      EchoRequest{std::nullopt, "ok"},
      [&successCount](EchoResponse resp) {
        Require(resp.text == "world", "T-P1-8 decoded response matches");
        ++successCount;
        throw std::runtime_error("user success callback threw");
      },
      [&rejectCount](const std::string&) { ++rejectCount; });

  transport->PushInboundFrame(
      PackFrame(102, EchoCodec::EncodeResponse(EchoResponse{rpc1, 0U, std::nullopt, "world"})));
  socket.Update();
  Require(successCount == 1, "T-P1-8 success callback invoked once");
  Require(rejectCount == 0, "T-P1-8 user success throw must not misreport as RPC decode/reject failure");
  Require(socketErrors.size() == 1U && socketErrors[0] == "user success callback threw",
          "T-P1-8 user success throw routed to SetErrorHandler");

  // 对比：载荷在 rpcId 字段之后损坏时，Decode 抛错只走该调用的 reject。
  int corruptSuccess = 0;
  std::vector<std::string> corruptRejects;
  const auto rpc2 = socket.Call(
      kEchoRpc,
      EchoRequest{std::nullopt, "corrupt"},
      [&corruptSuccess](EchoResponse) { ++corruptSuccess; },
      [&corruptRejects](const std::string& err) { corruptRejects.push_back(err); });
  Bytes brokenPayload = EchoCodec::EncodeResponse(EchoResponse{rpc2, std::nullopt, std::nullopt, ""});
  // 追加截断的 string 字段（field 1, wireType 2, length 10, 仅 1 字节内容）。
  brokenPayload.push_back(0x0a);
  brokenPayload.push_back(0x0a);
  brokenPayload.push_back(0x61);
  transport->PushInboundFrame(PackFrame(102, brokenPayload));
  socket.Update();
  Require(corruptSuccess == 0, "T-P1-8 corrupted response must not invoke success");
  Require(corruptRejects.size() == 1U, "T-P1-8 corrupted response invokes reject once");
  std::printf("[PASS] T-P1-8: C++ RpcSocket isolates user onSuccess exceptions from response decode failures\n");
}

void TestF04ExpireReentrancyAndNoexceptDestructorIsolation() {
  static_assert(std::is_nothrow_destructible_v<RpcSocket>,
                "F-04 ~RpcSocket() must be noexcept");

  // Part A: ExpireRequests 期间在 reject 回调中重入 Call / Close 不得引发迭代器失效 UB。
  {
    auto raw = std::make_unique<MockTransport>();
    RpcSocket socket(std::move(raw));
    socket.Connect();
    socket.Update();

    int expiredCallbacks = 0;
    int reentrantClosedRejects = 0;
    for (int idx = 0; idx < 4; ++idx) {
      socket.Call(
          kEchoRpc,
          EchoRequest{std::nullopt, "expire"},
          [](EchoResponse) {},
          [&socket, &expiredCallbacks, &reentrantClosedRejects](const std::string& reason) {
            Require(reason == "RPC timeout", "F-04a expired reason is RPC timeout");
            const int order = ++expiredCallbacks;
            if (order == 1) {
              Require(socket.IsConnected(), "F-04a socket still connected on first expiry");
              socket.Call(
                  kEchoRpc,
                  EchoRequest{std::nullopt, "reentrant"},
                  [](EchoResponse) {},
                  [&reentrantClosedRejects](const std::string&) { ++reentrantClosedRejects; },
                  std::chrono::seconds(5));
            } else if (order == 2) {
              socket.Close();
            }
          },
          std::chrono::milliseconds(1));
    }

    std::this_thread::sleep_for(std::chrono::milliseconds(15));
    socket.Update();
    Require(expiredCallbacks == 4, "F-04a all 4 expired callbacks fired safely despite reentrant Call/Close");
    Require(reentrantClosedRejects == 1, "F-04a reentrant call settled once when subsequent Close ran");
  }

  // Part B: Close() 与 ~RpcSocket() 中多个抛异常的 reject 及抛异常的 errorHandler_ 均不得中断其余回调或触发 std::terminate。
  int dtorNotified = 0;
  int errorHandlerSeen = 0;
  {
    auto raw = std::make_unique<MockTransport>();
    RpcSocket socket(std::move(raw));
    socket.SetErrorHandler([&errorHandlerSeen](std::string) {
      ++errorHandlerSeen;
      if (errorHandlerSeen == 1) {
        throw std::runtime_error("errorHandler itself threw");
      }
    });
    socket.Connect();
    socket.Update();

    for (int idx = 0; idx < 3; ++idx) {
      socket.Call(
          kEchoRpc,
          EchoRequest{std::nullopt, "dtor"},
          [](EchoResponse) {},
          [&dtorNotified, idx](const std::string&) {
            ++dtorNotified;
            if (idx == 0) throw std::runtime_error("reject std::exception");
            if (idx == 2) throw 42;
          });
    }
    // 不调用 Close()，直接离开作用域验证 ~RpcSocket() noexcept 吞掉回调异常并通知全部 3 项。
  }
  Require(dtorNotified == 3, "F-04b ~RpcSocket() notified all 3 pending calls despite throwing callbacks");
  Require(errorHandlerSeen == 2, "F-04b throwing reject callbacks forwarded to errorHandler safely");

  // Part C (GPT P1-3): transport_->Close() 抛异常时，显式 Close() 与 ~RpcSocket() 均不能跳过 RejectAll。
  {
    auto raw = std::make_unique<MockTransport>();
    raw->onClose = []() { throw std::runtime_error("adapter close fault"); };
    RpcSocket socket(std::move(raw));
    std::vector<std::string> errorNotices;
    int rejectedCount = 0;
    socket.SetErrorHandler([&errorNotices](std::string msg) { errorNotices.push_back(std::move(msg)); });
    socket.Connect();
    socket.Update();

    socket.Call(
        kEchoRpc,
        EchoRequest{std::nullopt, "p1-3-explicit-1"},
        [](EchoResponse) {},
        [&rejectedCount](const std::string&) { ++rejectedCount; });
    socket.Call(
        kEchoRpc,
        EchoRequest{std::nullopt, "p1-3-explicit-2"},
        [](EchoResponse) {},
        [&rejectedCount](const std::string&) { ++rejectedCount; });

    socket.Close();
    socket.Close();
    Require(rejectedCount == 2, "P1-3 explicit Close() must still reject all pending RPCs when transport Close throws");
    Require(errorNotices.size() == 1U && errorNotices[0] == "adapter close fault",
            "P1-3 adapter close exception must be reported once to errorHandler");
  }

  {
    int dtorRejected = 0;
    {
      auto raw = std::make_unique<MockTransport>();
      raw->onClose = []() { throw 99; };
      RpcSocket socket(std::move(raw));
      socket.SetErrorHandler([](std::string) { throw std::runtime_error("errorHandler boom"); });
      socket.Connect();
      socket.Update();

      socket.Call(
          kEchoRpc,
          EchoRequest{std::nullopt, "p1-3-dtor-1"},
          [](EchoResponse) {},
          [&dtorRejected](const std::string&) { ++dtorRejected; });
      socket.Call(
          kEchoRpc,
          EchoRequest{std::nullopt, "p1-3-dtor-2"},
          [](EchoResponse) {},
          [&dtorRejected](const std::string&) { ++dtorRejected; });
    }
    Require(dtorRejected == 2, "P1-3 ~RpcSocket() noexcept must settle all pending RPCs even when adapter Close and errorHandler throw");
  }

  std::printf("[PASS] F-04: C++ RpcSocket ExpireRequests reentrancy, Close transport fault recovery, and ~RpcSocket() noexcept isolation verified\n");
}

}  // namespace

int main() {
  TestTP04SyncSendFailureRevokesPendingOnce();
  TestTP18SuccessCallbackThrowIsolatedFromDecodeFailure();
  TestF04ExpireReentrancyAndNoexceptDestructorIsolation();
  return 0;
}
