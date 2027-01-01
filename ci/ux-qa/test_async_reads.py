import unittest

from check_async_reads import findings


class AsyncReads(unittest.TestCase):
    def test_scopes(self):
        source = """
        async move {
            a.get_value();
            spawn_local(async { work().await; a.get_untracked(); });
            a.get_value();
            if let Ok(x) = work().await {
                a.with_value(f);
            }
            b
                .get_value();
            async move { b.get_value() };
            b.try_get_value();
        }
        b.get_value();
        """
        self.assertEqual([n for n, _ in findings(source)], [4, 7, 10])

    def test_comments_and_literals(self):
        source = '''
        async fn run() {
            // .await
            a.get_value();
            f().await;
            /* a.get_value() */
            let s = r#" " } .get_value() "#;
            // allow-async-read: process-wide cache
            a.get_value();
            // allow-async-read:
            b.get_value();
        }
        '''
        self.assertEqual([n for n, _ in findings(source)], [11])
