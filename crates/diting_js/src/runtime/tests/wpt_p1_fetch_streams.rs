//! Regression tests for WHATWG Streams `ReadableStreamCancel` disturbed semantics
//! and `Response.prototype.bodyUsed` (`fetch/api/response/response-stream-disturbed-6.any.js`).

use super::common::setup_runtime;

#[tokio::test(flavor = "current_thread")]
async fn response_stream_disturbed_on_cancel_errored_and_closed() {
    let mut rt = setup_runtime("<!doctype html><html><body></body></html>");
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                const out = {};

                // Subtest 1: non-closed stream + reader.read()
                {
                    const stream = new ReadableStream();
                    const response = new Response(stream);
                    const onCtor = response.bodyUsed;
                    const reader = stream.getReader();
                    const afterReader = response.bodyUsed;
                    reader.read();
                    const afterRead = response.bodyUsed;
                    out.nonClosedRead = { onCtor, afterReader, afterRead };
                }

                // Subtest 2: non-closed stream + reader.cancel()
                {
                    const stream = new ReadableStream();
                    const response = new Response(stream);
                    const onCtor = response.bodyUsed;
                    const reader = stream.getReader();
                    const afterReader = response.bodyUsed;
                    await reader.cancel();
                    const afterCancel = response.bodyUsed;
                    out.nonClosedCancel = { onCtor, afterReader, afterCancel };
                }

                // Subtest 3: closed stream + reader.read()
                {
                    const stream = new ReadableStream({
                        start(c) { c.close(); }
                    });
                    const response = new Response(stream);
                    const onCtor = response.bodyUsed;
                    const reader = stream.getReader();
                    const afterReader = response.bodyUsed;
                    await reader.read();
                    const afterRead = response.bodyUsed;
                    out.closedRead = { onCtor, afterReader, afterRead };
                }

                // Subtest 4: errored stream + reader.read()
                {
                    const sentinel = new Error("some error");
                    const stream = new ReadableStream({
                        start(c) { c.error(sentinel); }
                    });
                    const response = new Response(stream);
                    const onCtor = response.bodyUsed;
                    const reader = stream.getReader();
                    const afterReader = response.bodyUsed;
                    let rejectedSame = false;
                    const p = reader.read().then(() => {}, (e) => { rejectedSame = (e === sentinel); });
                    const afterReadSync = response.bodyUsed;
                    await p;
                    out.erroredRead = { onCtor, afterReader, afterReadSync, rejectedSame };
                }

                // Subtest 5 (the exact WPT regression): errored stream + reader.cancel()
                {
                    const sentinel = new Error("some error");
                    const stream = new ReadableStream({
                        start(c) { c.error(sentinel); }
                    });
                    const response = new Response(stream);
                    const onCtor = response.bodyUsed;
                    const reader = stream.getReader();
                    const afterReader = response.bodyUsed;
                    let rejectedSame = false;
                    const p = reader.cancel().then(() => {}, (e) => { rejectedSame = (e === sentinel); });
                    const afterCancelSync = response.bodyUsed;
                    await p;
                    const afterCancelAwait = response.bodyUsed;
                    out.erroredReaderCancel = {
                        onCtor,
                        afterReader,
                        afterCancelSync,
                        afterCancelAwait,
                        rejectedSame,
                    };
                }

                // Direct ReadableStream.prototype.cancel() on an already-errored unlocked stream
                {
                    const sentinel = new Error("errored direct cancel");
                    const stream = new ReadableStream({
                        start(c) { c.error(sentinel); }
                    });
                    const response = new Response(stream);
                    let rejectedSame = false;
                    const p = stream.cancel().then(() => {}, (e) => { rejectedSame = (e === sentinel); });
                    const afterCancelSync = response.bodyUsed;
                    await p;
                    let ctorThrewOnDisturbed = false;
                    try {
                        new Response(stream);
                    } catch (e) {
                        ctorThrewOnDisturbed = e instanceof TypeError;
                    }
                    out.erroredDirectCancel = {
                        afterCancelSync,
                        rejectedSame,
                        ctorThrewOnDisturbed,
                    };
                }

                // Closed stream + reader.cancel() and direct stream.cancel()
                {
                    const s1 = new ReadableStream({ start(c) { c.close(); } });
                    const r1 = new Response(s1);
                    const reader1 = s1.getReader();
                    const p1 = reader1.cancel();
                    const syncReaderCancel = r1.bodyUsed;
                    const resolvedVal1 = await p1;

                    const s2 = new ReadableStream({ start(c) { c.close(); } });
                    const r2 = new Response(s2);
                    const p2 = s2.cancel();
                    const syncDirectCancel = r2.bodyUsed;
                    const resolvedVal2 = await p2;

                    out.closedCancel = {
                        syncReaderCancel,
                        resolvedUndef1: resolvedVal1 === undefined,
                        syncDirectCancel,
                        resolvedUndef2: resolvedVal2 === undefined,
                    };
                }

                // Locked stream + stream.cancel() must reject with TypeError and NOT disturb
                {
                    const stream = new ReadableStream();
                    const response = new Response(stream);
                    const reader = stream.getReader();
                    let rejectedTypeError = false;
                    try {
                        await stream.cancel();
                    } catch (e) {
                        rejectedTypeError = e instanceof TypeError;
                    }
                    const bodyUsedAfterLockedCancel = response.bodyUsed;
                    reader.releaseLock();
                    // Released reader.cancel() must reject with TypeError and NOT disturb
                    let releasedReaderRejected = false;
                    try {
                        await reader.cancel();
                    } catch (e) {
                        releasedReaderRejected = e instanceof TypeError;
                    }
                    const bodyUsedAfterReleasedCancel = response.bodyUsed;
                    out.lockedAndReleasedCancel = {
                        rejectedTypeError,
                        bodyUsedAfterLockedCancel,
                        releasedReaderRejected,
                        bodyUsedAfterReleasedCancel,
                    };
                }

                return JSON.stringify(out);
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();

    let v: serde_json::Value =
        serde_json::from_str(result.value.unwrap().as_str().unwrap()).unwrap();

    assert_eq!(v["nonClosedRead"]["onCtor"], false);
    assert_eq!(v["nonClosedRead"]["afterReader"], false);
    assert_eq!(v["nonClosedRead"]["afterRead"], true);

    assert_eq!(v["nonClosedCancel"]["onCtor"], false);
    assert_eq!(v["nonClosedCancel"]["afterReader"], false);
    assert_eq!(v["nonClosedCancel"]["afterCancel"], true);

    assert_eq!(v["closedRead"]["onCtor"], false);
    assert_eq!(v["closedRead"]["afterReader"], false);
    assert_eq!(v["closedRead"]["afterRead"], true);

    assert_eq!(v["erroredRead"]["onCtor"], false);
    assert_eq!(v["erroredRead"]["afterReader"], false);
    assert_eq!(v["erroredRead"]["afterReadSync"], true);
    assert_eq!(v["erroredRead"]["rejectedSame"], true);

    assert_eq!(v["erroredReaderCancel"]["onCtor"], false);
    assert_eq!(v["erroredReaderCancel"]["afterReader"], false);
    assert_eq!(v["erroredReaderCancel"]["afterCancelSync"], true);
    assert_eq!(v["erroredReaderCancel"]["afterCancelAwait"], true);
    assert_eq!(v["erroredReaderCancel"]["rejectedSame"], true);

    assert_eq!(v["erroredDirectCancel"]["afterCancelSync"], true);
    assert_eq!(v["erroredDirectCancel"]["rejectedSame"], true);
    assert_eq!(v["erroredDirectCancel"]["ctorThrewOnDisturbed"], true);

    assert_eq!(v["closedCancel"]["syncReaderCancel"], true);
    assert_eq!(v["closedCancel"]["resolvedUndef1"], true);
    assert_eq!(v["closedCancel"]["syncDirectCancel"], true);
    assert_eq!(v["closedCancel"]["resolvedUndef2"], true);

    assert_eq!(v["lockedAndReleasedCancel"]["rejectedTypeError"], true);
    assert_eq!(
        v["lockedAndReleasedCancel"]["bodyUsedAfterLockedCancel"],
        false
    );
    assert_eq!(v["lockedAndReleasedCancel"]["releasedReaderRejected"], true);
    assert_eq!(
        v["lockedAndReleasedCancel"]["bodyUsedAfterReleasedCancel"],
        false
    );
}
