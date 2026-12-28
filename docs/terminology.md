# MPTP 协议栈中的 Client/Server/Servlet/Service

## 连接层

在连接的层面，主动发起连接的一方叫作 client ，通过监听被动接受连接的一方叫作 server;
MPTP 连接建立后，双方在连接和功能的层面上就是一样的，没有 client 和 server 的区别。

## 消息层

在连接的基础上的消息层，主动发送请求的一方叫作 client , 接受请求并进行处理的一方叫作 servlet 。
就设计能力而言，基于 smux 的 MPTP 双方完全有可能同时向对方发起新的 channel 来发送请求。


## 应用层

从软件架构上来说，servlet 一定是和一个可复用连接（例如 smux，例如 QUIC）绑定的，但是一个 servlet 上可以具有多个应用 (app)
例如 mptp 协议上提供的请求处理能力，就是一种应用。
同时 servlet 本身也能支持其他应用，例如，可以实现一种 ssh over smux channel 的应用和 mptp 上的
