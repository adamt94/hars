"""SoCo 0.31.1 threaded event transport with explicit rejection handling."""

from soco.events import Subscription as ThreadedSubscription


class Subscription(ThreadedSubscription):
    def _request(self, method, url, headers, success, unconditional=None):
        # requests.Response is falsy on HTTP errors. SoCo can silently skip
        # both raise_for_status and success for a rejected SUBSCRIBE/renewal.
        accepted = False

        def acknowledge(response_headers):
            nonlocal accepted
            success(response_headers)
            accepted = True

        if method != "SUBSCRIBE":
            return super()._request(method, url, headers, success, unconditional)
        super()._request(method, url, headers, acknowledge, unconditional)
        if not accepted:
            # Let SoCo cancel the lease and invoke auto_renew_fail.
            raise ConnectionError("Speaker rejected subscription")
