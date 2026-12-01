import AuthenticationServices
import Capacitor
import Foundation
import Security

@objc(ParaphBridgeViewController)
final class ParaphBridgeViewController: CAPBridgeViewController {
    override func capacitorDidLoad() {
        bridge?.registerPluginInstance(ParaphTransport())
    }
}

@objc(ParaphTransport)
final class ParaphTransport: CAPPlugin, CAPBridgedPlugin, URLSessionWebSocketDelegate,
    ASWebAuthenticationPresentationContextProviding, @unchecked Sendable {
    let identifier = "ParaphTransport"
    let jsName = "ParaphTransport"
    let pluginMethods: [CAPPluginMethod] = [
        CAPPluginMethod(name: "configure", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "request", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "connect", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "send", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "disconnect", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "authenticate", returnType: CAPPluginReturnPromise),
    ]

    // The Capacitor methods and URLSession delegate access state on the main queue.
    private var server: String?
    private var generation = 0
    private var cookies: [String: HTTPCookie] = [:]
    private var authentication: ASWebAuthenticationSession?
    private var sockets: [Int: URLSessionWebSocketTask] = [:]

    private lazy var session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpShouldSetCookies = false
        configuration.httpCookieStorage = nil
        configuration.urlCache = nil
        configuration.timeoutIntervalForRequest = 15
        return URLSession(configuration: configuration, delegate: self, delegateQueue: .main)
    }()

    @objc func configure(_ call: CAPPluginCall) {
        DispatchQueue.main.async {
            let value = call.getString("server")
            let next = value.flatMap(URL.init(string:)).flatMap(Self.origin)
            guard value == "" || next != nil else {
                call.reject("Invalid Paraph server")
                return
            }
            if self.server != next {
                self.sockets.values.forEach { $0.cancel(with: .goingAway, reason: nil) }
                self.sockets.removeAll()
                self.generation += 1
                self.server = next
                self.cookies = self.loadCookies()
            }
            call.resolve()
        }
    }

    @objc func request(_ call: CAPPluginCall) {
        DispatchQueue.main.async {
            guard let address = call.getString("url"), let url = URL(string: address),
                  ["http", "https"].contains(url.scheme), let origin = Self.origin(url),
                  let method = call.getString("method") else {
                call.reject("Invalid request URL")
                return
            }
            let probe = method == "GET" && ["/healthz", "/api/v1/health"].contains(url.path)
            guard probe || (origin == self.server && (url.path.hasPrefix("/api/v1/") || url.path.hasPrefix("/s/"))) else {
                call.reject("Request is outside the connected Paraph server")
                return
            }
            var request = URLRequest(url: url)
            request.httpMethod = method
            for (name, value) in call.getObject("headers") ?? [:] {
                if let value = value as? String,
                   ["accept", "content-type", "x-filename"].contains(name.lowercased()) {
                    request.setValue(value, forHTTPHeaderField: name)
                }
            }
            if let body = call.getString("body") {
                guard let bytes = Data(base64Encoded: body) else {
                    call.reject("Invalid request body")
                    return
                }
                request.httpBody = bytes
            }
            request.setValue("ios", forHTTPHeaderField: "X-Paraph-Client")
            if !probe { self.addCookies(to: &request) }
            let generation = self.generation
            self.session.dataTask(with: request) { data, response, error in
                guard error == nil, let response = response as? HTTPURLResponse else {
                    call.reject(error?.localizedDescription ?? "Paraph did not send an HTTP response")
                    return
                }
                if !probe && generation == self.generation {
                    self.receiveCookies(from: response, url: url)
                }
                let headers = ["Content-Type", "Content-Disposition", "Location"].reduce(into: [String: String]()) {
                    $0[$1] = response.value(forHTTPHeaderField: $1)
                }
                call.resolve([
                    "status": response.statusCode,
                    "headers": headers,
                    "body": (data ?? Data()).base64EncodedString(),
                ])
            }.resume()
        }
    }

    private static func origin(_ url: URL) -> String? {
        guard var components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              let scheme = components.scheme, let host = components.host, !host.isEmpty,
              components.user == nil, components.password == nil else { return nil }
        switch scheme {
        case "https", "http": break
        case "wss": components.scheme = "https"
        case "ws": components.scheme = "http"
        default: return nil
        }
        if (components.scheme == "https" && components.port == 443)
            || (components.scheme == "http" && components.port == 80) {
            components.port = nil
        }
        components.path = ""
        components.query = nil
        components.fragment = nil
        return components.string
    }

    private func addCookies(to request: inout URLRequest) {
        let now = Date()
        let active = cookies.values.filter { $0.expiresDate.map { $0 > now } ?? true }
        for (name, value) in HTTPCookie.requestHeaderFields(with: active) {
            request.setValue(value, forHTTPHeaderField: name)
        }
    }

    private func receiveCookies(from response: HTTPURLResponse, url: URL) {
        guard let raw = response.value(forHTTPHeaderField: "Set-Cookie") else { return }
        // Foundation coalesces repeated header fields. Expires contains a comma followed by a date.
        let fields = raw.replacingOccurrences(
            of: ",\\s*(?=(?:__Host-)?paraph_[A-Za-z0-9_\\-]+=)", with: "\n", options: .regularExpression
        )
        for field in fields.split(separator: "\n") {
            for cookie in HTTPCookie.cookies(withResponseHeaderFields: ["Set-Cookie": String(field)], for: url) {
                guard cookie.name.hasPrefix("paraph_") || cookie.name.hasPrefix("__Host-paraph_") else { continue }
                guard cookie.path == "/", !field.lowercased().contains("; domain=") else { continue }
                if cookie.value.isEmpty || cookie.expiresDate.map({ $0 <= Date() }) == true {
                    cookies.removeValue(forKey: cookie.name)
                } else {
                    // Paraph emits Secure cookies on HTTPS and on loopback HTTP only.
                    let loopback = url.host == "localhost" || url.host == "[::1]" || url.host == "::1"
                        || url.host?.hasPrefix("127.") == true
                    if cookie.isSecure && url.scheme != "https" && !loopback { continue }
                    cookies[cookie.name] = cookie
                }
            }
        }
        saveCookies()
    }

    private var keychainQuery: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "dev.mrkaran.paraph.cookies",
            kSecAttrAccount as String: "server",
        ]
    }

    private func loadCookies() -> [String: HTTPCookie] {
        var query = keychainQuery
        query[kSecReturnData as String] = true
        var result: CFTypeRef?
        guard let server, SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data,
              let saved = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
              saved["origin"] as? String == server,
              let properties = saved["cookies"] as? [[String: Any]] else { return [:] }
        return properties.reduce(into: [:]) { jar, entry in
            let fields = Dictionary(uniqueKeysWithValues: entry.map { (HTTPCookiePropertyKey($0.key), $0.value) })
            if let cookie = HTTPCookie(properties: fields), let expires = cookie.expiresDate, expires > Date() {
                jar[cookie.name] = cookie
            }
        }
    }

    private func saveCookies() {
        guard let server else { return }
        let properties = cookies.values.filter { $0.expiresDate != nil }.compactMap { cookie in
            cookie.properties.map { Dictionary(uniqueKeysWithValues: $0.map { ($0.key.rawValue, $0.value) }) }
        }
        let saved: [String: Any] = ["origin": server, "cookies": properties]
        guard let data = try? PropertyListSerialization.data(fromPropertyList: saved, format: .binary, options: 0) else {
            return
        }
        var query = keychainQuery
        let fields = [kSecValueData as String: data]
        let updated = SecItemUpdate(query as CFDictionary, fields as CFDictionary)
        if updated == errSecItemNotFound {
            query[kSecValueData as String] = data
            query[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            SecItemAdd(query as CFDictionary, nil)
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    @objc func connect(_ call: CAPPluginCall) {
        DispatchQueue.main.async {
            guard let id = call.getInt("id"), let address = call.getString("url"), let url = URL(string: address),
                  let server = self.server, Self.origin(url) == server, ["ws", "wss"].contains(url.scheme),
                  url.path.hasPrefix("/api/v1/docs/"), url.path.hasSuffix("/ws") else {
                call.reject("Invalid Paraph WebSocket address")
                return
            }
            var request = URLRequest(url: url)
            self.addCookies(to: &request)
            let socket = self.session.webSocketTask(with: request)
            socket.maximumMessageSize = 16 * 1024 * 1024
            self.sockets[id] = socket
            socket.resume()
            call.resolve()
        }
    }

    @objc func send(_ call: CAPPluginCall) {
        DispatchQueue.main.async {
            guard let id = call.getInt("id"), let socket = self.sockets[id],
                  let encoded = call.getString("data"), let data = Data(base64Encoded: encoded) else {
                call.reject("Invalid WebSocket frame")
                return
            }
            socket.send(.data(data)) { error in
                if let error { call.reject(error.localizedDescription) }
                else { call.resolve() }
            }
        }
    }

    @objc func disconnect(_ call: CAPPluginCall) {
        DispatchQueue.main.async {
            if let id = call.getInt("id"), let socket = self.sockets.removeValue(forKey: id) {
                socket.cancel(with: .normalClosure, reason: nil)
            }
            call.resolve()
        }
    }

    private func receive(id: Int, socket: URLSessionWebSocketTask) {
        socket.receive { result in
            DispatchQueue.main.async {
                guard self.sockets[id] === socket else { return }
                switch result {
                case .success(let frame):
                    if case .data(let data) = frame {
                        self.notifyListeners("socket", data: ["id": id, "kind": "message", "data": data.base64EncodedString()])
                    }
                    self.receive(id: id, socket: socket)
                case .failure:
                    self.finish(socket, code: socket.closeCode.rawValue, reason: socket.closeReason)
                }
            }
        }
    }

    private func finish(_ socket: URLSessionWebSocketTask, code: Int, reason: Data?) {
        guard let id = sockets.first(where: { $0.value === socket })?.key else { return }
        sockets.removeValue(forKey: id)
        notifyListeners("socket", data: [
            "id": id, "kind": "close", "code": code == 0 ? 1006 : code,
            "reason": reason.flatMap { String(data: $0, encoding: .utf8) } ?? "",
        ])
    }

    func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask, didOpenWithProtocol protocolName: String?) {
        guard let id = sockets.first(where: { $0.value === webSocketTask })?.key else { return }
        notifyListeners("socket", data: ["id": id, "kind": "open"])
        receive(id: id, socket: webSocketTask)
    }

    func urlSession(_ session: URLSession, webSocketTask: URLSessionWebSocketTask,
                    didCloseWith closeCode: URLSessionWebSocketTask.CloseCode, reason: Data?) {
        finish(webSocketTask, code: closeCode.rawValue, reason: reason)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        if let socket = task as? URLSessionWebSocketTask {
            finish(socket, code: socket.closeCode.rawValue, reason: socket.closeReason)
        }
    }

    @objc func authenticate(_ call: CAPPluginCall) {
        DispatchQueue.main.async {
            guard self.authentication == nil, self.bridge?.viewController?.view.window != nil,
                  let address = call.getString("url"), let url = URL(string: address),
                  ["https", "http"].contains(url.scheme) else {
                call.reject("Unable to open the sign-in browser")
                return
            }
            let auth = ASWebAuthenticationSession(url: url, callbackURLScheme: "paraph") { url, error in
                DispatchQueue.main.async {
                    self.authentication = nil
                    if let url { call.resolve(["url": url.absoluteString]) }
                    else { call.reject(error?.localizedDescription ?? "Sign-in was canceled") }
                }
            }
            auth.presentationContextProvider = self
            self.authentication = auth
            if !auth.start() {
                self.authentication = nil
                call.reject("Unable to start the sign-in browser")
            }
        }
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        bridge?.viewController?.view.window ?? ASPresentationAnchor()
    }
}
