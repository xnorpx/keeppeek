type KeepPeekBootstrapWindow = Window & {
	__keeppeekRtcCertificate?: Promise<RTCCertificate | null>;
	__keeppeekReadyRtcCertificate?: RTCCertificate | null;
};

let readyCertificate: RTCCertificate | null = null;
let subscribedWindow: KeepPeekBootstrapWindow | null = null;

function syncBootstrappedCertificate(): RTCCertificate | null {
	if (typeof window === 'undefined') return null;
	const bootstrapWindow = window as KeepPeekBootstrapWindow;
	if (bootstrapWindow.__keeppeekReadyRtcCertificate) {
		readyCertificate = bootstrapWindow.__keeppeekReadyRtcCertificate;
	}
	if (subscribedWindow !== bootstrapWindow && bootstrapWindow.__keeppeekRtcCertificate) {
		subscribedWindow = bootstrapWindow;
		void bootstrapWindow.__keeppeekRtcCertificate.then(
			(certificate) => {
				if (certificate) readyCertificate = certificate;
			},
			() => undefined
		);
	}
	return readyCertificate;
}

/** Creates a peer connection that reuses the pre-generated ECDSA DTLS certificate when it is valid. */
export function createPeerConnection(): RTCPeerConnection {
	const certificate = syncBootstrappedCertificate();
	if (
		certificate &&
		certificate.expires > Date.now() + 60_000 &&
		typeof RTCPeerConnection.generateCertificate === 'function'
	) {
		try {
			return new RTCPeerConnection({ certificates: [certificate] });
		} catch {
			// Fall back to default certificate generation when the browser rejects the cached certificate.
		}
	}
	return new RTCPeerConnection();
}
