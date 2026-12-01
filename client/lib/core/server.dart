import 'package:grpc/grpc.dart';
import 'package:grpc/grpc_connection_interface.dart';
import 'package:grpc/grpc_or_grpcweb.dart';
import 'package:ourchat/core/const.dart';
import 'package:ourchat/core/log.dart';
import 'package:ourchat/service/basic/server/v1/server.pb.dart';
import 'package:ourchat/service/basic/v1/basic.pbgrpc.dart';
import 'package:ourchat/service/ourchat/v1/ourchat.pbgrpc.dart';

class OurChatInterceptor implements ClientInterceptor {
  String token = "";
  void setToken(String t) {
    token = t;
  }

  @override
  ResponseFuture<R> interceptUnary<Q, R>(
    ClientMethod<Q, R> method,
    Q request,
    CallOptions options,
    ClientUnaryInvoker<Q, R> invoker,
  ) {
    var newOptions = options.mergedWith(
      CallOptions(metadata: {'authorization': "Bearer $token"}),
    );
    return invoker(method, request, newOptions);
  }

  @override
  ResponseStream<R> interceptStreaming<Q, R>(
    ClientMethod<Q, R> method,
    Stream<Q> requests,
    CallOptions options,
    ClientStreamingInvoker<Q, R> invoker,
  ) {
    var newOptions = options.mergedWith(
      CallOptions(metadata: {'authorization': "Bearer $token"}),
    );
    return invoker(method, requests, newOptions);
  }
}

class OurChatServer {
  String host;
  String? uniqueIdentifier, serverName;
  int port;
  int? ping;
  RunningStatus? serverStatus;
  late ClientChannelBase channel;
  ServerVersion? serverVersion;
  ServerVersion? minimumClientVersion;
  OurChatInterceptor? interceptor;
  bool? isTLS;

  String baseUrl() {
    return "http${isTLS == true ? 's' : ''}://$host:$port/v1";
  }

  OurChatServiceClient newStub() {
    return OurChatServiceClient(channel, interceptors: [interceptor!]);
  }

  OurChatServer(this.host, this.port, bool ssl) {
    // try ssl/tls connection
    if (!ssl) {
      logger.w("Switch to insecure connection");
      isTLS = false;
    } else {
      isTLS = true;
    }
    channel = GrpcOrGrpcWebClientChannel.toSingleEndpoint(
      host: host,
      port: port,
      transportSecure: ssl,
    );
  }

  static const _probeTimeout = Duration(seconds: 8);

  static Future<bool> tlsEnabled(String host, int port) async {
    final channel = GrpcOrGrpcWebClientChannel.toSingleEndpoint(
      host: host,
      port: port,
      transportSecure: true,
    );
    try {
      await BasicServiceClient(
        channel,
      ).ping(PingRequest(), options: CallOptions(timeout: _probeTimeout));
      return true;
    } on GrpcError {
      return false;
    } finally {
      await channel.shutdown();
    }
  }

  Future getServerInfo() async {
    BasicServiceClient stub = BasicServiceClient(channel);
    try {
      int beginTime = DateTime.now().millisecondsSinceEpoch;
      await stub.ping(
        PingRequest(),
        options: CallOptions(timeout: _probeTimeout),
      );
      int endTime = DateTime.now().millisecondsSinceEpoch;
      ping = endTime - beginTime;

      var res = await stub.getServerInfo(
        GetServerInfoRequest(),
        options: CallOptions(timeout: _probeTimeout),
      );
      serverStatus = res.status;
      uniqueIdentifier = res.uniqueIdentifier;
      serverVersion = res.serverVersion;
      minimumClientVersion = res.minimumClientVersion;
      serverName = res.serverName;
      return okStatusCode;
    } on GrpcError catch (e) {
      logger.e("Failed to get server info: ${e.message}");
      return e.code;
    } catch (e) {
      logger.e("Failed to get server info: $e");
      return unknownStatusCode;
    }
  }
}
