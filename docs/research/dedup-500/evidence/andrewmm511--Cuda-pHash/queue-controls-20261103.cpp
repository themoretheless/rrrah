#include "work_queue.hpp"
#include <future>
#include <thread>
#include <chrono>
#include <iostream>
int main() {
 using namespace std::chrono_literals;
 WorkQueue q(1,"owned");
 auto a=static_cast<Image*>(::operator new(1));
 auto b=static_cast<Image*>(::operator new(1));
 q.push(a);
 std::promise<void> entered,done;
 auto started=entered.get_future();auto completed=done.get_future();
 std::thread producer([&]{entered.set_value();q.push(b);done.set_value();});
 started.wait();
 bool initiallyBlocked=completed.wait_for(100ms)==std::future_status::timeout;
 q.setSentinel();
 bool sentinelLeavesBlocked=completed.wait_for(100ms)==std::future_status::timeout;
 auto first=q.pop();
 bool rescued=completed.wait_for(1s)==std::future_status::ready;
 producer.join();auto second=q.pop();auto terminal=q.pop();
 std::cout<<"{\"initially_blocked\":"<<initiallyBlocked<<",\"sentinel_leaves_producer_blocked\":"<<sentinelLeavesBlocked<<",\"pop_rescues_producer\":"<<rescued<<",\"distinct_items_preserved\":"<<(first==a&&second==b)<<",\"terminal_null\":"<<(terminal==nullptr)<<"}\n";
 ::operator delete(a);::operator delete(b);
}
