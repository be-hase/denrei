/** A refusal with its HTTP status and a short reason for the response and the logs. */
export class Refusal extends Error {
  constructor(
    readonly status: number,
    readonly reason: string,
    readonly retryAfter?: number,
  ) {
    super(reason);
  }
}

/** 400: the request isn't well-formed. */
export const malformed = (reason: string) => new Refusal(400, reason);
/** 403: a signature or a combination doesn't check out. */
export const forbidden = (reason: string) => new Refusal(403, reason);
/** 413: the request body or the APNs payload is too large. */
export const tooLarge = (reason: string) => new Refusal(413, reason);
