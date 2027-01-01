import unittest

from check_regtest_receipt import check, rare_offsets


class IndexCheck(unittest.TestCase):
    def test_discontiguous_ranges_and_epoch_boundary(self):
        first = 5_000_000_000
        epoch = 210_000 * first
        self.assertEqual(rare_offsets([[1, 4], [first - 2, first + 2], [epoch, epoch + 1]], 8),
                         [(first, 5), (epoch, 7)])
        with self.assertRaises(ValueError):
            rare_offsets([], 546)

    def test_independent_index_can_disagree_with_receipt(self):
        txid = "f" * 64
        point = txid + ":1"
        inscription = txid + "i0"
        raw = 9007199254740993
        expected = dict(vout=1, address="receiver", value_sats=546, op_return=False,
                        inscriptions=[dict(id=inscription, offset=10)],
                        rare_sats=[dict(number=5_000_000_000, offset=5)],
                        runes=[dict(rune_id="1:1", amount_raw=str(raw))])
        receipt = dict(network="regtest", state="confirmed", outputs=[expected],
                       txid=txid, assets_match_index=True)
        row = dict(address="receiver", value=546, indexed=True, spent=False, outpoint=point,
                   inscriptions=[inscription], sat_ranges=[[4_999_999_995, 5_000_000_541]],
                   runes={"TOKEN": {"amount": raw}})
        responses = {"/output/" + point: row, "/rune/TOKEN": {"id": "1:1"},
                     "/inscription/" + inscription: {"satpoint": point + ":10"}}
        self.assertEqual(check(receipt, responses.__getitem__), 1)
        for key, wrong in (("runes", {"TOKEN": {"amount": raw - 1}}), ("sat_ranges", [[1, 547]]),
                           ("inscriptions", []), ("address", "other"), ("indexed", False)):
            original, row[key] = row[key], wrong
            with self.assertRaises(ValueError):
                check(receipt, responses.__getitem__)
            row[key] = original
        responses["/inscription/" + inscription]["satpoint"] = point + ":11"
        with self.assertRaises(ValueError):
            check(receipt, responses.__getitem__)


if __name__ == "__main__":
    unittest.main()
